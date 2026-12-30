//! Control Panel Forms Index, Visual Form Builder, Connect & Settings Handlers
//! (`T11.6`, `T11.7`, Paraframe `F1`–`F8`).
//!
//! Endpoints (mounted under `/cp` inside `cp_routes_with_upload_limit` with session auth, CSRF,
//! and RBAC guards):
//! - `GET    /cp/forms`                          — Forms Index (`Forms/Index`, F1 & F2)
//! - `POST   /cp/forms`                          — Create form from starter preset (F3)
//! - `POST   /cp/forms/{handle}/duplicate`       — Duplicate form config & Blueprint
//! - `DELETE /cp/forms/{handle}`                 — Delete form, Blueprint, submissions & private files
//! - `GET    /cp/forms/{handle}/builder`         — 3-Panel Visual Form Builder (`Forms/Builder`, F4 & F5)
//! - `PUT    /cp/forms/{handle}/blueprint`       — Save form Blueprint atomically with ETag check
//! - `POST   /cp/forms/{handle}/blueprint/preview` — Compile YAML + Draft 2020-12 JSON Schema in-memory
//! - `GET    /cp/forms/{handle}/connect`         — Connect tab (`Forms/Connect`, F6 & F7)
//! - `PUT    /cp/forms/{handle}/connect`         — Save Connect rules (emails, Slack, webhooks)
//! - `POST   /cp/forms/{handle}/connect/test`    — Send test Email / Slack / Webhook delivery
//! - `GET    /cp/forms/{handle}/settings`        — Settings & Automagic URL tab (`Forms/Settings`, F8)
//! - `PUT    /cp/forms/{handle}/settings`        — Save Automagic, limits, privacy & anti-spam settings

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::props;
use laravel::routing::Params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::models::{
    AutomagicConfig, CaptchaConfig, CaptchaProvider, ConnectConfig, FormCapMode, FormConfig,
    FormLimits, FormRuntimeStatus, FormStarterPreset, IpStorageMode, PrivacyConfig, SpamConfig,
    validate_form_handle,
};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType,
    SectionPlacement, compile_blueprint_to_json_schema,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::compat::mail::{MailHealthSummary, mail_health_summary};
use crate::http::handlers::cp::blueprints::EditableSectionDto;
use crate::http::handlers::cp::entries::{
    build_graph_hints, forbidden_response, format_relative_time, json_no_store, load_user_roles,
    not_found_response, read_json_payload, record_cp_audit, roles_allow_any, roles_allow_permission,
    wants_json_api,
};
use crate::models::{Role, User};
use crate::services::form_connect::{
    FormConnectConfig as RuntimeConnectConfig, FormConnectService, reject_header_control_chars,
};
use crate::services::form_spam::FormSpamConfig as RuntimeSpamConfig;
use crate::services::form_submissions::{FormSubmissionCounts, FormSubmissionService};
use crate::state::AppState;

// =============================================================================
// RBAC Permission Matrices (`R11.1 §7`)
// =============================================================================

/// Permissions allowing a user to view the Forms section or open a form workspace.
pub const FORMS_VIEW_PERMISSIONS: &[&str] = &[
    "forms.view",
    "forms.manage",
    "submissions.view",
    "submissions.manage",
    "submissions.export",
    "submissions.delete",
];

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
// Request Payloads
// =============================================================================

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateFormPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    handle: String,
    #[serde(default = "default_starter_contact")]
    starter: String,
    #[serde(default = "default_true")]
    store: bool,
}

fn default_starter_contact() -> String {
    "contact".to_owned()
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFormBlueprintPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    sections: Vec<EditableSectionDto>,
    #[serde(default)]
    expected_etag: Option<String>,
}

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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFormSettingsPayload {
    settings: FormSettingsDto,
    #[serde(default)]
    expected_etag: Option<String>,
}

// =============================================================================
// Helpers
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

pub(crate) async fn build_workspace_header(
    graph: &ContentGraph,
    form: &FormConfig,
    user: &User,
    roles: &[Role],
    now: DateTime<Utc>,
) -> FormWorkspaceHeaderDto {
    let counts = FormSubmissionService::counts_by_form()
        .await
        .ok()
        .and_then(|mut map| map.remove(&form.handle))
        .unwrap_or_default();

    let active_in_window = if form.limits.cap_mode != FormCapMode::Unlimited {
        FormSubmissionService::count_active_in_window(form, None, now)
            .await
            .unwrap_or(counts.total)
    } else {
        counts.total
    };
    let status = form.runtime_status(now, active_in_window);

    let base_url = public_base_url(graph);
    let preview_path = if form.automagic.enabled && !form.entry_scoped {
        Some(format!("/f/{}", form.handle))
    } else {
        None
    };
    let preview_url = preview_path
        .as_ref()
        .map(|p| format!("{base_url}{p}"));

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
        can_view_submissions: user_can_view_submissions(user, roles, &form.handle),
        can_manage_submissions: user_can_manage_submissions(user, roles, &form.handle),
        can_export_submissions: user_can_export_submissions(user, roles, &form.handle),
        can_delete_submissions: user_can_delete_submissions(user, roles, &form.handle),
    }
}

fn editable_blueprint_from_graph(
    graph: &ContentGraph,
    form: &FormConfig,
) -> EditableFormBlueprintDto {
    let etag = graph.form_etags.get(&form.handle).cloned();
    if let Some(bp) = graph.blueprint_for_form(form) {
        let sections = bp
            .sections
            .iter()
            .map(|(key, sec)| EditableSectionDto {
                key: key.clone(),
                display: sec.display.clone(),
                placement: match sec.placement {
                    SectionPlacement::Main => "main".to_owned(),
                    SectionPlacement::Sidebar => "sidebar".to_owned(),
                },
                fields: sec.fields.clone(),
            })
            .collect();
        EditableFormBlueprintDto {
            handle: form.handle.clone(),
            title: bp.title.clone(),
            description: bp.description.clone(),
            sections,
            etag,
        }
    } else {
        EditableFormBlueprintDto {
            handle: form.handle.clone(),
            title: form.title.clone(),
            description: form.description.clone(),
            sections: vec![EditableSectionDto {
                key: "main".to_owned(),
                display: "Fields".to_owned(),
                placement: "main".to_owned(),
                fields: Vec::new(),
            }],
            etag,
        }
    }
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

fn validate_and_build_form_blueprint(
    state: &AppState,
    form: &FormConfig,
    graph: &ContentGraph,
    title: Option<&str>,
    description: Option<String>,
    sections_in: Vec<EditableSectionDto>,
) -> Result<(Blueprint, String, Value), Vec<FieldError>> {
    let mut errors: Vec<FieldError> = Vec::new();
    if sections_in.is_empty() {
        errors.push(FieldError::new(
            "sections",
            "Form blueprint must have at least one section.",
        ));
    }

    let mut sections = IndexMap::new();
    let mut seen_handles: HashSet<String> = HashSet::new();

    for (sec_idx, sec) in sections_in.into_iter().enumerate() {
        let key = sec.key.trim().to_owned();
        if key.is_empty() {
            errors.push(FieldError::new(
                format!("sections.{sec_idx}.key"),
                "Section key cannot be empty.",
            ));
            continue;
        }
        if sections.contains_key(&key) {
            errors.push(FieldError::new(
                format!("sections.{sec_idx}.key"),
                format!("Duplicate section key '{key}'."),
            ));
            continue;
        }
        let placement = match sec.placement.trim() {
            "sidebar" => SectionPlacement::Sidebar,
            _ => SectionPlacement::Main,
        };

        for (field_idx, entry) in sec.fields.iter().enumerate() {
            let base_path = format!("sections.{sec_idx}.fields.{field_idx}");
            match entry {
                BlueprintFieldEntry::Inline(def) => {
                    validate_form_field_def(def, &base_path, &mut seen_handles, &mut errors);
                }
                BlueprintFieldEntry::Presentation(pres) => {
                    if pres.id.as_deref().is_some_and(|s| s.trim().is_empty()) {
                        errors.push(FieldError::new(
                            format!("{base_path}.id"),
                            "Layout item ID cannot be blank when specified.",
                        ));
                    }
                }
                BlueprintFieldEntry::Import { import, .. } => {
                    if !graph.fieldsets.contains_key(import) {
                        errors.push(FieldError::new(
                            format!("{base_path}.import"),
                            format!("Unknown fieldset '{import}'."),
                        ));
                    }
                }
            }
        }

        sections.insert(
            key,
            BlueprintSection {
                display: if sec.display.trim().is_empty() {
                    "Fields".to_owned()
                } else {
                    sec.display.trim().to_owned()
                },
                placement,
                fields: sec.fields,
            },
        );
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let bp = Blueprint {
        handle: form.handle.clone(),
        namespace: "forms".to_owned(),
        title: title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&form.title)
            .to_owned(),
        description,
        icon: None,
        color: None,
        sections,
    };

    if let Err(err) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) {
        return Err(vec![FieldError::new("sections", err.to_string())]);
    }

    let mut yaml = serde_saphyr::to_string_with_options(&bp, frontmatter_serializer_options())
        .map_err(|e| vec![FieldError::new("sections", e.to_string())])?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    if let Err(err) = Blueprint::from_yaml_str(&yaml) {
        return Err(vec![FieldError::new("sections", err.to_string())]);
    }

    let hints = build_graph_hints(state, graph);
    let json_schema =
        compile_blueprint_to_json_schema(&bp, &graph.fieldsets, &graph.blocks, &hints)
            .map_err(|e| vec![FieldError::new("sections", e.to_string())])?;

    Ok((bp, yaml, json_schema))
}

fn validate_form_field_def(
    def: &FieldDefinition,
    path: &str,
    seen_handles: &mut HashSet<String>,
    errors: &mut Vec<FieldError>,
) {
    let handle = def.handle.trim();
    if handle.is_empty()
        || !handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || handle.starts_with('_')
    {
        errors.push(FieldError::new(
            format!("{path}.handle"),
            format!("Field handle '{handle}' must use lowercase letters, digits, and underscores (not starting with '_')."),
        ));
    } else if !seen_handles.insert(handle.to_owned()) {
        errors.push(FieldError::new(
            format!("{path}.handle"),
            format!("Duplicate field handle '{handle}'."),
        ));
    }

    if !def.field_type.is_form_safe() {
        errors.push(FieldError::new(
            format!("{path}.type"),
            format!(
                "Field type '{}' is not allowed on public forms.",
                def.field_type.as_str()
            ),
        ));
    }

    if def.field_type == FieldType::Group
        && let Some(raw_children) = def.config.get("fields")
        && let Ok(children) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw_children.clone())
    {
        let mut child_seen = HashSet::new();
        for (cidx, child) in children.iter().enumerate() {
            if let BlueprintFieldEntry::Inline(cdef) = child {
                if cdef.field_type == FieldType::Group {
                    errors.push(FieldError::new(
                        format!("{path}.config.fields.{cidx}.type"),
                        "Nested groups inside a group are not supported on forms.",
                    ));
                } else {
                    validate_form_field_def(
                        cdef,
                        &format!("{path}.config.fields.{cidx}"),
                        &mut child_seen,
                        errors,
                    );
                }
            }
        }
    }
}

fn is_valid_env_var_name(name: &str) -> bool {
    let t = name.trim();
    !t.is_empty()
        && t.len() <= 128
        && t.as_bytes()[0].is_ascii_uppercase()
        && t.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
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
        {
            status.insert(env_name.to_owned(), runtime_cfg.get_env(env_name).is_some());
        }
        if rule
            .channel
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            status.insert(
                "SLACK_BOT_TOKEN".to_owned(),
                runtime_cfg.get_env("SLACK_BOT_TOKEN").is_some(),
            );
        }
    }
    for rule in &connect.webhooks {
        if let Some(env_name) = rule
            .secret_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            status.insert(env_name.to_owned(), runtime_cfg.get_env(env_name).is_some());
        }
    }
    status
}

fn build_captcha_env_status(
    captcha: &CaptchaConfig,
    spam_cfg: &RuntimeSpamConfig,
) -> BTreeMap<String, bool> {
    let mut status = BTreeMap::new();
    let defaults: &[&str] = match captcha.provider {
        CaptchaProvider::None => &[],
        CaptchaProvider::Turnstile => &["TURNSTILE_SITE_KEY", "TURNSTILE_SECRET_KEY"],
        CaptchaProvider::Hcaptcha => &["HCAPTCHA_SITE_KEY", "HCAPTCHA_SECRET_KEY"],
        CaptchaProvider::Altcha => &["ALTCHA_HMAC_KEY"],
    };
    for name in defaults {
        status.insert((*name).to_owned(), spam_cfg.get_env(name).is_some());
    }
    if let Some(custom) = captcha
        .site_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        status.insert(custom.to_owned(), spam_cfg.get_env(custom).is_some());
    }
    if let Some(custom) = captcha
        .secret_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        status.insert(custom.to_owned(), spam_cfg.get_env(custom).is_some());
    }
    status
}

fn validate_connect_config(connect: &ConnectConfig) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut email_ids = HashSet::new();
    for (idx, rule) in connect.emails.iter().enumerate() {
        let p = format!("connect.emails.{idx}");
        if rule.id.trim().is_empty() || !email_ids.insert(rule.id.clone()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Email rule ID must be non-empty and unique.",
            ));
        }
        if rule.name.trim().is_empty() {
            errors.push(FieldError::new(
                format!("{p}.name"),
                "Email rule name is required.",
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
    }

    let mut slack_ids = HashSet::new();
    for (idx, rule) in connect.slack.iter().enumerate() {
        let p = format!("connect.slack.{idx}");
        if rule.id.trim().is_empty() || !slack_ids.insert(rule.id.clone()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Slack rule ID must be non-empty and unique.",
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
            && !is_valid_env_var_name(env_name)
        {
            errors.push(FieldError::new(
                format!("{p}.webhook_env"),
                "Use an environment variable name (e.g. STOKE_SLACK_WEBHOOK), never a raw webhook URL.",
            ));
        }
    }

    let mut hook_ids = HashSet::new();
    for (idx, rule) in connect.webhooks.iter().enumerate() {
        let p = format!("connect.webhooks.{idx}");
        if rule.id.trim().is_empty() || !hook_ids.insert(rule.id.clone()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Webhook rule ID must be non-empty and unique.",
            ));
        }
        let parsed = url::Url::parse(rule.url.trim());
        match parsed {
            Ok(u)
                if matches!(u.scheme(), "http" | "https")
                    && !rule.url.chars().any(char::is_control)
                    && u.username().is_empty()
                    && u.password().is_none() => {}
            _ => {
                errors.push(FieldError::new(
                    format!("{p}.url"),
                    "Webhook URL must be a clean http:// or https:// URL without embedded credentials.",
                ));
            }
        }
        if let Some(env_name) = rule
            .secret_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !is_valid_env_var_name(env_name)
        {
            errors.push(FieldError::new(
                format!("{p}.secret_env"),
                "Use an environment variable name (e.g. STOKE_CRM_WEBHOOK_SECRET), never a raw secret.",
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_settings_dto(settings: &FormSettingsDto) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    if settings.title.trim().is_empty() {
        errors.push(FieldError::new("settings.title", "Form title is required."));
    }
    if let Some(ref redirect) = settings.automagic.redirect_url {
        let t = redirect.trim();
        if !t.is_empty() {
            let safe_rel = t.starts_with('/') && !t.starts_with("//") && !t.contains('\\');
            let safe_http =
                url::Url::parse(t).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
            if t.chars().any(char::is_control) || (!safe_rel && !safe_http) {
                errors.push(FieldError::new(
                    "settings.automagic.redirect_url",
                    "Redirect URL must be a relative path (/thanks) or http(s) URL.",
                ));
            }
        }
    }
    if let (Some(opens), Some(closes)) = (settings.limits.opens_at, settings.limits.closes_at)
        && closes <= opens
    {
        errors.push(FieldError::new(
            "settings.limits.closes_at",
            "Close date must be after the open date.",
        ));
    }
    if settings.limits.cap_mode != FormCapMode::Unlimited
        && settings.limits.cap_count.unwrap_or(0) == 0
    {
        errors.push(FieldError::new(
            "settings.limits.cap_count",
            "Enter a maximum submission count greater than 0.",
        ));
    }
    if let Some(env_name) = settings
        .spam
        .captcha
        .site_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_valid_env_var_name(env_name)
    {
        errors.push(FieldError::new(
            "settings.spam.captcha.site_key_env",
            "Use an environment variable name (e.g. TURNSTILE_SITE_KEY), never a raw key.",
        ));
    }
    if let Some(env_name) = settings
        .spam
        .captcha
        .secret_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_valid_env_var_name(env_name)
    {
        errors.push(FieldError::new(
            "settings.spam.captcha.secret_key_env",
            "Use an environment variable name (e.g. TURNSTILE_SECRET_KEY), never a raw secret.",
        ));
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn store_conflict_or_error(err: StoreError) -> Response {
    match err {
        StoreError::EtagMismatch {
            expected, actual, ..
        } => json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "conflict",
                "message": "This form was modified in another session. Reload to get the latest version.",
                "expectedEtag": expected,
                "actualEtag": actual,
            }),
        ),
        StoreError::AlreadyExists { id, .. } => json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "validation_failed",
                "message": format!("A form with handle '{id}' already exists."),
                "errors": { "handle": [format!("A form with handle '{id}' already exists.")] },
            }),
        ),
        other => json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "validation_failed",
                "message": other.to_string(),
            }),
        ),
    }
}

// =============================================================================
// Handlers: Forms Index, Create, Duplicate, Delete (`T11.6`)
// =============================================================================

/// `GET /cp/forms` — Forms index page (`Forms/Index`, Paraframe `F1` & `F2`).
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    let graph = state.content_store.load();
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let base_url = public_base_url(&graph);
    let now = Utc::now();

    let counts_map: HashMap<String, FormSubmissionCounts> =
        FormSubmissionService::counts_by_form()
            .await
            .unwrap_or_default();

    let mut rows: Vec<FormIndexRowDto> = Vec::new();
    let mut open_count = 0usize;
    let mut scheduled_count = 0usize;
    let mut closed_count = 0usize;

    for form in graph.forms.values() {
        if !user_can_view_form(&user, &roles, &form.handle) {
            continue;
        }
        let c = counts_map.get(&form.handle).cloned().unwrap_or_default();
        let active_in_window = if form.limits.cap_mode != FormCapMode::Unlimited {
            FormSubmissionService::count_active_in_window(form, None, now)
                .await
                .unwrap_or(c.total)
        } else {
            c.total
        };
        let status = form.runtime_status(now, active_in_window);
        match status {
            FormRuntimeStatus::Open => open_count += 1,
            FormRuntimeStatus::Scheduled => scheduled_count += 1,
            FormRuntimeStatus::Closed | FormRuntimeStatus::LimitReached => closed_count += 1,
        }

        let public_path = if form.automagic.enabled && !form.entry_scoped {
            Some(format!("/f/{}", form.handle))
        } else {
            None
        };
        let public_url = public_path.as_ref().map(|p| format!("{base_url}{p}"));

        rows.push(FormIndexRowDto {
            handle: form.handle.clone(),
            title: form.title.clone(),
            description: form.description.clone(),
            entry_scoped: form.entry_scoped,
            automagic_enabled: form.automagic.enabled,
            public_path,
            public_url,
            runtime_status: runtime_status_slug(status).to_owned(),
            store: form.store,
            submissions_count: c.total,
            cap_max: if form.limits.cap_mode != FormCapMode::Unlimited {
                form.limits.cap_count
            } else {
                None
            },
            unread_count: c.unread,
            spam_count: c.spam,
            last_submission_at: c.last_submitted_at.map(|t| t.to_rfc3339()),
            last_submission_relative: c.last_submitted_at.map(|t| format_relative_time(t, now)),
            can_manage: user_can_manage_form(&user, &roles, Some(&form.handle)),
            can_view_submissions: user_can_view_submissions(&user, &roles, &form.handle),
            builder_url: format!("{cp_prefix}/forms/{}/builder", form.handle),
            submissions_url: format!("{cp_prefix}/forms/{}/submissions", form.handle),
        });
    }

    let can_create = user_can_manage_form(&user, &roles, None);
    let status_counts = json!({
        "all": rows.len(),
        "open": open_count,
        "scheduled": scheduled_count,
        "closed": closed_count,
    });

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "forms": rows,
                "statusCounts": status_counts,
                "canCreate": can_create,
            }),
        ));
    }

    Ok(render_cp(
        "Forms/Index",
        props! {
            forms => rows,
            statusCounts => status_counts,
            canCreate => can_create,
        },
    )
    .into_response())
}

/// `POST /cp/forms` — Create a new form + Blueprint from a starter preset (`frame:wvryf9ada4`).
pub async fn store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_form(&user, &roles, None) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.manage",
            None,
            "Forms",
            "manage forms",
            Some("forms"),
        )
        .await);
    }

    let wants_json = wants_json_api(&request);
    let payload: CreateFormPayload = read_json_payload(&mut request).await?;

    let title = payload.title.trim().to_owned();
    let handle = payload.handle.trim().to_ascii_lowercase();
    let mut field_errors = Vec::new();
    if title.is_empty() {
        field_errors.push(FieldError::new("title", "Form title is required."));
    }
    if let Err(err) = validate_form_handle(&handle) {
        field_errors.push(FieldError::new("handle", err.to_string()));
    }
    if !field_errors.is_empty() {
        return Err(to_invalid_input(&field_errors, None).into());
    }

    let preset = match payload.starter.trim().to_ascii_lowercase().as_str() {
        "blank" => FormStarterPreset::Blank,
        "event_rsvp" | "rsvp" => FormStarterPreset::EventRsvp,
        "newsletter" | "newsletter_signup" => FormStarterPreset::NewsletterSignup,
        _ => FormStarterPreset::Contact,
    };

    let (config, blueprint) = preset.scaffold(&handle, &title, payload.store);
    let created = match state.content_store.create_form(config, blueprint).await {
        Ok(res) => res,
        Err(err) => return Ok(store_conflict_or_error(err)),
    };

    record_cp_audit(
        &user,
        "form.create",
        Some(format!("content/forms/{}.yaml", created.0.handle)),
        Some(format!(
            "Created form '{}' (starter: {})",
            created.0.title, payload.starter
        )),
        None,
        Some(created.2.clone()),
    )
    .await;

    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let builder_url = format!("{cp_prefix}/forms/{}/builder", created.0.handle);

    if wants_json {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "handle": created.0.handle,
                "etag": created.2,
                "redirectUrl": builder_url,
            }),
        ));
    }

    if let Ok(session) = request.session() {
        session.flash("success", format!("Created form \"{}\".", created.0.title));
    }
    Ok(Redirect::to(builder_url).into_response())
}

/// `POST /cp/forms/{handle}/duplicate` — Duplicate a form and its Blueprint.
pub async fn duplicate(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_form(&user, &roles, Some(&handle)) || !user_can_manage_form(&user, &roles, None) {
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
    let Some(existing) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };
    let Some(existing_bp) = graph.blueprint_for_form(&existing).map(|b| (**b).clone()) else {
        return Ok(not_found_response(&request, "Form blueprint not found."));
    };

    let mut new_handle = format!("{handle}_copy");
    let mut suffix = 2usize;
    while graph.forms.contains_key(&new_handle) || validate_form_handle(&new_handle).is_err() {
        let base_max = 56usize.min(handle.len());
        new_handle = format!("{}_copy_{suffix}", &handle[..base_max]);
        suffix += 1;
    }

    let mut new_cfg = existing;
    new_cfg.handle = new_handle.clone();
    new_cfg.title = format!("{} (Copy)", new_cfg.title);
    new_cfg.blueprint = format!("forms/{new_handle}");

    let mut new_bp = existing_bp;
    new_bp.handle = new_handle.clone();
    new_bp.namespace = "forms".to_owned();
    new_bp.title = new_cfg.title.clone();

    let created = match state.content_store.create_form(new_cfg, new_bp).await {
        Ok(res) => res,
        Err(err) => return Ok(store_conflict_or_error(err)),
    };

    record_cp_audit(
        &user,
        "form.duplicate",
        Some(format!("content/forms/{}.yaml", created.0.handle)),
        Some(format!("Duplicated form '{handle}' -> '{}'", created.0.handle)),
        None,
        Some(created.2.clone()),
    )
    .await;

    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let builder_url = format!("{cp_prefix}/forms/{}/builder", created.0.handle);

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "handle": created.0.handle,
                "title": created.0.title,
                "redirectUrl": builder_url,
            }),
        ));
    }

    if let Ok(session) = request.session() {
        session.flash("success", format!("Duplicated form as \"{}\".", created.0.title));
    }
    Ok(Redirect::to(builder_url).into_response())
}

/// `DELETE /cp/forms/{handle}` — Permanently delete form config, Blueprint, submissions & private uploads.
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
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
            "delete forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(existing) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };
    let before_hash = graph.form_etags.get(&handle).cloned();

    if let Err(err) = state.content_store.delete_form(&handle, None).await {
        return Ok(store_conflict_or_error(err));
    }

    let deleted_submissions =
        FormSubmissionService::delete_all_for_form(state.root_dir.as_ref(), &handle)
            .await
            .unwrap_or(0);

    record_cp_audit(
        &user,
        "form.delete",
        Some(format!("content/forms/{handle}.yaml")),
        Some(format!(
            "Deleted form '{}' and {deleted_submissions} submission(s)",
            existing.title
        )),
        before_hash,
        None,
    )
    .await;

    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let index_url = format!("{cp_prefix}/forms");

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "deletedHandle": handle,
                "deletedSubmissions": deleted_submissions,
                "redirectUrl": index_url,
            }),
        ));
    }

    if let Ok(session) = request.session() {
        session.flash("success", format!("Deleted form \"{}\".", existing.title));
    }
    Ok(Redirect::to(index_url).into_response())
}

// =============================================================================
// Handlers: 3-Panel Visual Form Builder (`T11.6`, F4 & F5)
// =============================================================================

/// `GET /cp/forms/{handle}/builder` — 3-Panel Visual Form Builder (`Forms/Builder`).
pub async fn builder(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form(&user, &roles, &handle) {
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
    let blueprint_dto = editable_blueprint_from_graph(&graph, &form);
    let hints = build_graph_hints(&state, &graph);
    let (initial_yaml, initial_json_schema) = graph
        .blueprint_for_form(&form)
        .map(|bp| {
            let yaml =
                serde_saphyr::to_string_with_options(bp.as_ref(), frontmatter_serializer_options())
                    .unwrap_or_default();
            let schema = compile_blueprint_to_json_schema(bp, &graph.fieldsets, &graph.blocks, &hints)
                .unwrap_or_else(|_| json!({}));
            (yaml, schema)
        })
        .unwrap_or_else(|| (String::new(), json!({})));

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "blueprint": blueprint_dto,
                "initialYaml": initial_yaml,
                "initialJsonSchema": initial_json_schema,
            }),
        ));
    }

    Ok(render_cp(
        "Forms/Builder",
        props! {
            workspace,
            blueprint => blueprint_dto,
            initialYaml => initial_yaml,
            initialJsonSchema => initial_json_schema,
        },
    )
    .into_response())
}

/// `PUT /cp/forms/{handle}/blueprint` — Save form Blueprint atomically with ETag check.
pub async fn update_blueprint(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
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
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };
    let before_hash = graph.form_etags.get(&handle).cloned();

    let payload: SaveFormBlueprintPayload = read_json_payload(&mut request).await?;

    let (bp, yaml, json_schema) = match validate_and_build_form_blueprint(
        &state,
        &form,
        &graph,
        payload.title.as_deref(),
        payload.description,
        payload.sections,
    ) {
        Ok(res) => res,
        Err(errs) => return Err(to_invalid_input(&errs, None).into()),
    };

    let (_, new_etag) = match state
        .content_store
        .save_form_with_blueprint(form, Some(bp), payload.expected_etag.as_deref())
        .await
    {
        Ok(res) => res,
        Err(err) => return Ok(store_conflict_or_error(err)),
    };

    record_cp_audit(
        &user,
        "form.blueprint.update",
        Some(format!("blueprints/forms/{handle}.yaml")),
        Some(format!("Updated blueprint for form '{handle}'")),
        before_hash,
        Some(new_etag.clone()),
    )
    .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "etag": new_etag,
            "yaml": yaml,
            "jsonSchema": json_schema,
        }),
    ))
}

/// `POST /cp/forms/{handle}/blueprint/preview` — Compile live YAML + Draft 2020-12 JSON Schema without saving.
pub async fn preview_blueprint(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form(&user, &roles, &handle) {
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

    let payload: SaveFormBlueprintPayload = read_json_payload(&mut request).await?;

    match validate_and_build_form_blueprint(
        &state,
        &form,
        &graph,
        payload.title.as_deref(),
        payload.description,
        payload.sections,
    ) {
        Ok((_, yaml, json_schema)) => Ok(json_no_store(
            StatusCode::OK,
            json!({
                "valid": true,
                "yaml": yaml,
                "jsonSchema": json_schema,
                "errors": [],
            }),
        )),
        Err(errs) => {
            let err_list: Vec<Value> = errs
                .iter()
                .map(|e| json!({ "path": e.field_path, "message": e.message }))
                .collect();
            Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "valid": false,
                    "yaml": "",
                    "jsonSchema": {},
                    "errors": err_list,
                }),
            ))
        }
    }
}

// =============================================================================
// Handlers: Connect Tab (`T11.7`, F6 & F7)
// =============================================================================

/// `GET /cp/forms/{handle}/connect` — Connect tab (`Forms/Connect`, emails, Slack, webhooks).
pub async fn connect(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    connect_cfg: Inject<RuntimeConnectConfig>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form(&user, &roles, &handle) {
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

    let latest_raw = FormSubmissionService::latest_deliveries_by_rule(&handle)
        .await
        .unwrap_or_default();
    let mut last_delivery_by_rule: BTreeMap<String, ConnectRuleLastDeliveryDto> = BTreeMap::new();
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

    if let Err(errs) = validate_connect_config(&payload.connect) {
        return Err(to_invalid_input(&errs, None).into());
    }

    form.connect = payload.connect;
    let (saved, new_etag) = match state
        .content_store
        .save_form(form, payload.expected_etag.as_deref())
        .await
    {
        Ok(res) => res,
        Err(err) => return Ok(store_conflict_or_error(err)),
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
        Err(err) => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "test_delivery_failed",
                "message": err.to_string(),
            }),
        )),
    }
}

// =============================================================================
// Handlers: Settings & Automagic URL Tab (`T11.7`, F8)
// =============================================================================

/// `GET /cp/forms/{handle}/settings` — Settings & Automagic URL tab (`Forms/Settings`).
pub async fn settings(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    spam_cfg: Inject<RuntimeSpamConfig>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form(&user, &roles, &handle) {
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
    let settings_dto = FormSettingsDto::from(&form);
    let captcha_env_status = build_captcha_env_status(&form.spam.captcha, &spam_cfg);
    let base_url = public_base_url(&graph);
    let embed_snippet = format!(r#"{{{{ form("{}") }}}}"#, form.handle);
    let etag = graph.form_etags.get(&handle).cloned();
    let can_delete = user_can_manage_form(&user, &roles, Some(&handle));

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "settings": settings_dto,
                "captchaEnvStatus": captcha_env_status,
                "publicBaseUrl": base_url,
                "embedSnippet": embed_snippet,
                "etag": etag,
                "canDelete": can_delete,
            }),
        ));
    }

    Ok(render_cp(
        "Forms/Settings",
        props! {
            workspace,
            settings => settings_dto,
            captchaEnvStatus => captcha_env_status,
            publicBaseUrl => base_url,
            embedSnippet => embed_snippet,
            etag,
            canDelete => can_delete,
        },
    )
    .into_response())
}

/// `PUT /cp/forms/{handle}/settings` — Validate & save form Settings atomically.
pub async fn update_settings(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    spam_cfg: Inject<RuntimeSpamConfig>,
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

    let payload: SaveFormSettingsPayload = read_json_payload(&mut request).await?;

    if let Err(errs) = validate_settings_dto(&payload.settings) {
        return Err(to_invalid_input(&errs, None).into());
    }

    let s = payload.settings;
    form.title = s.title.trim().to_owned();
    form.description = s
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    form.store = s.store;
    form.entry_scoped = s.entry_scoped;
    form.require_login = s.require_login;
    form.automagic = s.automagic;
    form.limits = s.limits;
    form.privacy = PrivacyConfig {
        retention_days: s.privacy.retention_days,
        spam_retention_days: s.privacy.spam_retention_days.clamp(1, 3650),
        ip_storage: match s.privacy.ip_storage {
            IpStorageMode::None => IpStorageMode::None,
            IpStorageMode::Hashed => IpStorageMode::Hashed,
            IpStorageMode::Full => IpStorageMode::Full,
        },
    };
    form.spam = s.spam.into();

    let (saved, new_etag) = match state
        .content_store
        .save_form(form, payload.expected_etag.as_deref())
        .await
    {
        Ok(res) => res,
        Err(err) => return Ok(store_conflict_or_error(err)),
    };

    record_cp_audit(
        &user,
        "form.settings.update",
        Some(format!("content/forms/{handle}.yaml")),
        Some(format!("Updated settings for form '{}'", saved.title)),
        before_hash,
        Some(new_etag.clone()),
    )
    .await;

    let updated_graph = state.content_store.load();
    let workspace = build_workspace_header(&updated_graph, &saved, &user, &roles, Utc::now()).await;
    let captcha_env_status = build_captcha_env_status(&saved.spam.captcha, &spam_cfg);
    let updated_settings = FormSettingsDto::from(saved.as_ref());

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "etag": new_etag,
            "settings": updated_settings,
            "workspace": workspace,
            "captchaEnvStatus": captcha_env_status,
        }),
    ))
}
