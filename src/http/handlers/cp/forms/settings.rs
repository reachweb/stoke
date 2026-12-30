//! Control Panel Form Settings & Automagic URL Handlers (`T11.7`, `F8`).

use std::collections::BTreeMap;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::props;
use laravel::routing::Params;
use serde::Deserialize;
use serde_json::json;
use stoke_core::models::{
    CaptchaConfig, FormCapMode, IpStorageMode, PrivacyConfig, is_valid_captcha_secret_key_env,
    is_valid_captcha_site_key_env,
};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    forbidden_response, json_no_store, load_user_roles, not_found_response, read_json_payload,
    record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::forms::{
    FormSettingsDto, build_workspace_header, map_store_error_response, public_base_url,
    user_can_manage_form, user_can_view_form_config,
};
use crate::models::User;
use crate::services::form_spam::FormSpamConfig as RuntimeSpamConfig;
use crate::state::AppState;

const MAX_FORM_TITLE_CHARS: usize = 120;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFormSettingsPayload {
    settings: FormSettingsDto,
    #[serde(default)]
    expected_etag: Option<String>,
}

/// Returns `.env` presence status for ALL standard CAPTCHA env vars (so switching providers in
/// the Settings UI reflects live `.env` readiness immediately) plus any allowlisted custom env
/// names configured on `captcha`.
fn build_captcha_env_status(
    captcha: &CaptchaConfig,
    spam_cfg: &RuntimeSpamConfig,
) -> BTreeMap<String, bool> {
    let mut status = BTreeMap::new();
    for site_var in ["TURNSTILE_SITE_KEY", "HCAPTCHA_SITE_KEY"] {
        status.insert(
            site_var.to_owned(),
            spam_cfg.get_captcha_site_key(site_var).is_some(),
        );
    }
    for secret_var in ["TURNSTILE_SECRET_KEY", "HCAPTCHA_SECRET_KEY", "ALTCHA_HMAC_KEY"] {
        status.insert(
            secret_var.to_owned(),
            spam_cfg.get_captcha_secret(secret_var).is_some(),
        );
    }
    if let Some(custom) = captcha
        .site_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && is_valid_captcha_site_key_env(custom)
    {
        status.insert(
            custom.to_owned(),
            spam_cfg.get_captcha_site_key(custom).is_some(),
        );
    }
    if let Some(custom) = captcha
        .secret_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && is_valid_captcha_secret_key_env(custom)
    {
        status.insert(
            custom.to_owned(),
            spam_cfg.get_captcha_secret(custom).is_some(),
        );
    }
    status
}

fn validate_settings_dto(settings: &FormSettingsDto) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let title = settings.title.trim();
    if title.is_empty() {
        errors.push(FieldError::new("settings.title", "Form title is required."));
    } else if title.chars().count() > MAX_FORM_TITLE_CHARS {
        errors.push(FieldError::new(
            "settings.title",
            format!("Form title must be at most {MAX_FORM_TITLE_CHARS} characters."),
        ));
    }

    if let Some(ref redirect) = settings.automagic.redirect_url {
        let t = redirect.trim();
        if !t.is_empty() {
            let safe_rel = t.starts_with('/') && !t.starts_with("//") && !t.contains('\\');
            let safe_http = url::Url::parse(t).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.username().is_empty()
                    && u.password().is_none()
            });
            if t.chars().any(|c| c.is_control() || c.is_whitespace()) || (!safe_rel && !safe_http)
            {
                errors.push(FieldError::new(
                    "settings.automagic.redirect_url",
                    "Redirect URL must be a relative path (/thanks) or credential-free http(s) URL.",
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

    if let Some(days) = settings.privacy.retention_days
        && !(1..=3_650).contains(&days)
    {
        errors.push(FieldError::new(
            "settings.privacy.retention_days",
            "Retention period must be between 1 and 3,650 days.",
        ));
    }

    if !(1..=365).contains(&settings.privacy.spam_retention_days) {
        errors.push(FieldError::new(
            "settings.privacy.spam_retention_days",
            "Spam retention must be between 1 and 365 days.",
        ));
    }

    if let Some(env_name) = settings
        .spam
        .captcha
        .site_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_valid_captcha_site_key_env(env_name)
    {
        errors.push(FieldError::new(
            "settings.spam.captcha.site_key_env",
            "Use an allowed CAPTCHA site-key env var (TURNSTILE_SITE_KEY*, HCAPTCHA_SITE_KEY*, or STOKE_CAPTCHA_*), never a raw key.",
        ));
    }
    if let Some(env_name) = settings
        .spam
        .captcha
        .secret_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_valid_captcha_secret_key_env(env_name)
    {
        errors.push(FieldError::new(
            "settings.spam.captcha.secret_key_env",
            "Use an allowed CAPTCHA secret env var (TURNSTILE_SECRET_KEY*, HCAPTCHA_SECRET_KEY*, ALTCHA_HMAC_KEY*, or STOKE_CAPTCHA_*), never a raw secret.",
        ));
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// `GET /cp/forms/{handle}/settings` — Settings & Automagic URL tab (`Forms/Settings`).
pub async fn settings(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    spam_cfg: Inject<RuntimeSpamConfig>,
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
        spam_retention_days: s.privacy.spam_retention_days.clamp(1, 365),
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
        Err(err) => return map_store_error_response(err),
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
