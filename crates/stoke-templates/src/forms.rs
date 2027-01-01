//! MiniJinja form rendering helpers (`{{ form(...) }}`, `form_open`, `form_fields`,
//! `form_honeypot`, `form_errors`, `form_old`, `form_close`) and Automagic standalone
//! public form page renderer (`T11.5`, `R11.1 §3`, Paraframe `F13`).
//!
//! Pure-Rust and context-free (zero `laravel-rust` dependency): signing tokens and resolving
//! CAPTCHA site keys happen through the injectable [`FormTokenSigner`] trait on
//! [`crate::TemplateEngineConfig`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use minijinja::value::Kwargs;
use minijinja::{Environment, Error, ErrorKind, State, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use stoke_core::augment::render_markdown;
use stoke_core::models::{CaptchaProvider, FormConfig, FormRuntimeStatus};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue, PresentationKind,
    ResolvedLayoutItem, ValidationRule,
};
use stoke_core::store::ContentGraph;

use crate::engine::{RenderScope, with_optional_render_scope, with_render_scope};
use crate::seo::escape_html_attr;

/// URL path serving the embedded standalone progressive script (`<= 4 KB` gzipped).
pub const STOKE_FORMS_JS_URL: &str = "/vendor/stoke-forms/forms.js";

/// One-shot PRG flash payload hydrated from the signed `stoke_form_flash` cookie.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FormFlashState {
    pub form: String,
    /// `"success"` or `"error"`.
    pub status: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    #[serde(default)]
    pub errors: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub old: BTreeMap<String, JsonValue>,
}

/// Context-free bridge for signing `_stoke_form_sig` tokens and reading public CAPTCHA site keys.
pub trait FormTokenSigner: Send + Sync {
    /// Mints a stateless HMAC-signed `_stoke_form_sig` token for `(form_handle, entry_id, issued_at)`.
    fn sign_form_token(
        &self,
        form_handle: &str,
        entry_id: Option<&str>,
        issued_at: DateTime<Utc>,
    ) -> Option<String>;

    /// Resolves a public CAPTCHA site key (e.g. `TURNSTILE_SITE_KEY`) from `.env` by env var name.
    fn resolve_captcha_site_key(&self, env_var: &str) -> Option<String>;

    /// Generates an Altcha JSON challenge payload (`{ algorithm, challenge, salt, signature, maxnumber }`).
    fn generate_altcha_challenge_json(
        &self,
        form_handle: &str,
        secret_key_env: Option<&str>,
    ) -> Option<String>;
}

/// Default no-op [`FormTokenSigner`] used in standalone `stoke-templates` unit tests and static export.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultFormTokenSigner;

impl FormTokenSigner for DefaultFormTokenSigner {
    fn sign_form_token(
        &self,
        _form_handle: &str,
        _entry_id: Option<&str>,
        _issued_at: DateTime<Utc>,
    ) -> Option<String> {
        None
    }

    fn resolve_captcha_site_key(&self, _env_var: &str) -> Option<String> {
        None
    }

    fn generate_altcha_challenge_json(
        &self,
        _form_handle: &str,
        _secret_key_env: Option<&str>,
    ) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OpenFormState {
    handle: String,
    emit_js: bool,
}

thread_local! {
    static OPEN_FORM_STACK: RefCell<Vec<OpenFormState>> = const { RefCell::new(Vec::new()) };
}

/// Replaces the thread-local open-form stack, returning the previous stack so
/// [`crate::engine::RenderScopeGuard`] can isolate nested renders and unwind cleanly on errors.
pub(crate) fn swap_open_form_stack(next: Vec<OpenFormState>) -> Vec<OpenFormState> {
    OPEN_FORM_STACK.with(|stack| std::mem::replace(&mut *stack.borrow_mut(), next))
}

/// Registers all 7 Stoke Form MiniJinja global functions on `env`.
pub(crate) fn register_form_functions(
    env: &mut Environment<'static>,
    signer: Arc<dyn FormTokenSigner>,
) {
    let signer_form = Arc::clone(&signer);
    env.add_function("form", move |state: &State, handle: String, kwargs: Kwargs| {
        render_form_helper(state, &handle, &kwargs, signer_form.as_ref())
    });

    let signer_open = Arc::clone(&signer);
    env.add_function("form_open", move |handle: String, kwargs: Kwargs| {
        render_form_open(&handle, &kwargs, signer_open.as_ref())
    });

    let signer_fields = Arc::clone(&signer);
    env.add_function("form_fields", move |handle: String| {
        render_form_fields_only(&handle, signer_fields.as_ref())
    });

    env.add_function("form_honeypot", render_form_honeypot);
    env.add_function("form_errors", render_form_errors);
    env.add_function("form_old", render_form_old);
    env.add_function("form_close", render_form_close);
}

fn extract_entry_id_kwarg(kwargs: &Kwargs) -> Option<String> {
    let val: Option<Value> = kwargs.get("entry").ok().flatten();
    let v = val?;
    if v.is_none() || v.is_undefined() {
        return None;
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    // Support passing an Entry object (`entry=entry`), reading its `.id` property.
    if let Ok(id_val) = v.get_attr("id")
        && let Some(s) = id_val.as_str()
    {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    None
}

fn resolve_form_action(
    scope: &RenderScope,
    handle: &str,
    custom_action: Option<&str>,
) -> Result<String, Error> {
    if let Some(act) = custom_action.map(str::trim).filter(|s| !s.is_empty()) {
        if act.chars().any(|c| c.is_control() || c.is_whitespace()) || act.contains('\\') {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "invalid form action URL: control characters, whitespace, and backslashes are not allowed",
            ));
        }
        if act.starts_with('/') {
            if act.starts_with("//") {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    "invalid form action URL: protocol-relative URLs are not allowed",
                ));
            }
            return Ok(act.to_owned());
        }
        let parsed = url::Url::parse(act).map_err(|_| {
            Error::new(
                ErrorKind::InvalidOperation,
                "invalid form action URL: must be a root-relative path or http(s) URL",
            )
        })?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "invalid form action URL: only credential-free http:// and https:// schemes are allowed",
            ));
        }
        return Ok(act.to_owned());
    }
    let path = format!("/forms/{handle}");
    if scope.form_static_export
        && let Some(base) = scope
            .form_action_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Ok(format!("{}{path}", base.trim_end_matches('/')));
    }
    Ok(path)
}

fn resolve_form_token_url(scope: &RenderScope, handle: &str, entry_id: Option<&str>) -> String {
    let base_path = match entry_id.filter(|s| !s.is_empty()) {
        Some(eid) => format!("/forms/{handle}/token?entry_id={}", url_encode_query(eid)),
        None => format!("/forms/{handle}/token"),
    };
    if scope.form_static_export
        && let Some(base) = scope
            .form_action_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return format!("{}{base_path}", base.trim_end_matches('/'));
    }
    base_path
}

fn url_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn form_has_file_field(graph: &ContentGraph, blueprint: Option<&Blueprint>) -> bool {
    let Some(bp) = blueprint else {
        return false;
    };
    let Ok(fields) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
        return false;
    };
    fields.iter().any(|rf| field_contains_file(&rf.field))
}

fn extract_group_children(field: &FieldDefinition) -> Vec<FieldDefinition> {
    let Some(raw) = field.config.get("fields") else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            BlueprintFieldEntry::Inline(def) => Some(def),
            _ => None,
        })
        .collect()
}

fn field_contains_file(field: &FieldDefinition) -> bool {
    if field.field_type == FieldType::File {
        return true;
    }
    extract_group_children(field).iter().any(field_contains_file)
}

fn active_flash_for<'a>(scope: &'a RenderScope, handle: &str) -> Option<&'a FormFlashState> {
    scope
        .form_flash
        .as_deref()
        .filter(|flash| flash.form == handle)
}

fn render_form_helper(
    state: &State,
    handle: &str,
    kwargs: &Kwargs,
    signer: &dyn FormTokenSigner,
) -> Result<Value, Error> {
    let entry_id = extract_entry_id_kwarg(kwargs);
    let js: bool = kwargs.get::<Option<bool>>("js")?.unwrap_or(false);
    let custom_action: Option<String> = kwargs.get("action")?;
    let custom_redirect: Option<String> = kwargs.get("redirect")?;
    let custom_class: Option<String> = kwargs.get("class")?;
    let custom_submit: Option<String> = kwargs.get("submit_label")?;

    let rendered_data = with_render_scope(|scope| {
        let Some(form) = scope.graph.form(handle).cloned() else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("form '{handle}' does not exist"),
            ));
        };
        let blueprint = scope.graph.blueprint_for_form(&form).cloned();
        let action = resolve_form_action(scope, handle, custom_action.as_deref())?;
        let token_url = resolve_form_token_url(scope, handle, entry_id.as_deref());
        let token = if scope.form_static_export {
            None
        } else {
            scope.mark_live_form_rendered();
            signer.sign_form_token(handle, entry_id.as_deref(), scope.effective_now())
        };
        let flash = active_flash_for(scope, handle).cloned();
        let redirect = custom_redirect
            .clone()
            .unwrap_or_else(|| scope.current_path.clone());
        let has_files = form_has_file_field(&scope.graph, blueprint.as_deref());
        let fields_html = build_fields_html(
            &scope.graph,
            &form,
            blueprint.as_deref(),
            flash.as_ref(),
            signer,
        );
        let honeypot_html = build_honeypot_html(&form);
        let captcha_html = build_captcha_html(&form, signer, scope.form_static_export);
        let emit_js = js || form.spam.captcha.provider == CaptchaProvider::Altcha;
        let form_html = build_complete_form_html(
            &form,
            &action,
            &token_url,
            token.as_deref(),
            &redirect,
            has_files,
            js,
            emit_js,
            custom_class.as_deref(),
            custom_submit.as_deref(),
            flash.as_ref(),
            &fields_html,
            &honeypot_html,
            &captcha_html,
        );
        Ok((
            form,
            blueprint,
            action,
            token_url,
            token,
            redirect,
            has_files,
            flash,
            fields_html,
            honeypot_html,
            captcha_html,
            form_html,
        ))
    })??;

    let (
        form,
        blueprint,
        action,
        token_url,
        token,
        redirect,
        has_files,
        flash,
        fields_html,
        honeypot_html,
        captcha_html,
        default_html,
    ) = rendered_data;

    // Check optional user override templates (`templates/forms/{handle}.html`, then `templates/forms/default.html`).
    let custom_tpl_name = format!("forms/{handle}.html");
    let override_tpl = state
        .env()
        .get_template(&custom_tpl_name)
        .ok()
        .or_else(|| state.env().get_template("forms/default.html").ok());

    if let Some(tpl) = override_tpl {
        let ctx = json!({
            "form": form.as_ref(),
            "blueprint": blueprint.as_deref(),
            "action": action,
            "token_url": token_url,
            "token": token,
            "redirect": redirect,
            "entry_id": entry_id,
            "has_files": has_files,
            "js": js,
            "flash": flash,
            "errors": flash.as_ref().map(|f| &f.errors),
            "old": flash.as_ref().map(|f| &f.old),
            "fields_html": fields_html,
            "honeypot_html": honeypot_html,
            "captcha_html": captcha_html,
            "default_html": default_html,
            "forms_js_url": STOKE_FORMS_JS_URL,
        });
        let html = tpl.render(Value::from_serialize(&ctx))?;
        return Ok(Value::from_safe_string(html));
    }

    Ok(Value::from_safe_string(default_html))
}

fn render_form_open(
    handle: &str,
    kwargs: &Kwargs,
    signer: &dyn FormTokenSigner,
) -> Result<Value, Error> {
    let entry_id = extract_entry_id_kwarg(kwargs);
    let js: bool = kwargs.get::<Option<bool>>("js")?.unwrap_or(false);
    let custom_action: Option<String> = kwargs.get("action")?;
    let custom_redirect: Option<String> = kwargs.get("redirect")?;
    let custom_class: Option<String> = kwargs.get("class")?;

    let (html, emit_js) = with_render_scope(|scope| {
        let Some(form) = scope.graph.form(handle) else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("form '{handle}' does not exist"),
            ));
        };
        let blueprint = scope.graph.blueprint_for_form(form);
        let action = resolve_form_action(scope, handle, custom_action.as_deref())?;
        let token_url = resolve_form_token_url(scope, handle, entry_id.as_deref());
        let token = if scope.form_static_export {
            None
        } else {
            scope.mark_live_form_rendered();
            signer.sign_form_token(handle, entry_id.as_deref(), scope.effective_now())
        };
        let redirect = custom_redirect
            .clone()
            .unwrap_or_else(|| scope.current_path.clone());
        let has_files = form_has_file_field(&scope.graph, blueprint.map(|b| &**b));
        let emit_js = js || form.spam.captcha.provider == CaptchaProvider::Altcha;

        Ok((
            build_form_open_tag(
                form,
                &action,
                &token_url,
                token.as_deref(),
                &redirect,
                has_files,
                js,
                custom_class.as_deref(),
            ),
            emit_js,
        ))
    })??;

    OPEN_FORM_STACK.with(|stack| {
        stack.borrow_mut().push(OpenFormState {
            handle: handle.to_owned(),
            emit_js,
        });
    });

    Ok(Value::from_safe_string(html))
}

fn render_form_fields_only(handle: &str, signer: &dyn FormTokenSigner) -> Result<Value, Error> {
    let html = with_render_scope(|scope| {
        let Some(form) = scope.graph.form(handle) else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("form '{handle}' does not exist"),
            ));
        };
        let blueprint = scope.graph.blueprint_for_form(form);
        let flash = active_flash_for(scope, handle);
        if !scope.form_static_export {
            scope.mark_live_form_rendered();
        }
        let mut out = build_fields_html(&scope.graph, form, blueprint.map(|b| &**b), flash, signer);
        out.push_str(&build_captcha_html(form, signer, scope.form_static_export));
        Ok(out)
    })??;
    Ok(Value::from_safe_string(html))
}

fn render_form_honeypot(handle: String) -> Result<Value, Error> {
    let html = with_render_scope(|scope| {
        let Some(form) = scope.graph.form(&handle) else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("form '{handle}' does not exist"),
            ));
        };
        Ok(build_honeypot_html(form))
    })??;
    Ok(Value::from_safe_string(html))
}

fn render_form_errors(handle: String, field: Option<String>) -> Result<Value, Error> {
    let val = with_optional_render_scope(|scope| {
        let Some(flash) = active_flash_for(scope, &handle) else {
            return if field.is_some() {
                Value::from_serialize(Vec::<String>::new())
            } else {
                Value::from_serialize(BTreeMap::<String, Vec<String>>::new())
            };
        };
        match field.as_deref() {
            Some(field_name) => {
                let list = flash.errors.get(field_name).cloned().unwrap_or_default();
                Value::from_serialize(list)
            }
            None => Value::from_serialize(&flash.errors),
        }
    })
    .unwrap_or_else(|| Value::from_serialize(Vec::<String>::new()));
    Ok(val)
}

fn render_form_old(handle: String, field: String, default: Option<Value>) -> Result<Value, Error> {
    let fallback = default.unwrap_or_else(|| Value::from(""));
    let val = with_optional_render_scope(|scope| {
        active_flash_for(scope, &handle)
            .and_then(|flash| flash.old.get(&field))
            .map(Value::from_serialize)
    })
    .flatten()
    .unwrap_or(fallback);
    Ok(val)
}

fn render_form_close(handle: Option<String>) -> Result<Value, Error> {
    let popped = OPEN_FORM_STACK.with(|stack| {
        let mut s = stack.borrow_mut();
        if let Some(ref target) = handle
            && let Some(pos) = s.iter().rposition(|item| &item.handle == target)
        {
            return Some(s.remove(pos));
        }
        s.pop()
    });
    let mut out = String::from("</form>");
    if popped.is_some_and(|item| item.emit_js) {
        let _ = write!(
            out,
            "\n<script src=\"{STOKE_FORMS_JS_URL}\" defer></script>"
        );
    }
    Ok(Value::from_safe_string(out))
}

// =============================================================================
// Core Accessible HTML Generators (Zero-JS + Opt-In Progressive Enhancement)
// =============================================================================

#[allow(clippy::too_many_arguments)]
fn build_form_open_tag(
    form: &FormConfig,
    action: &str,
    token_url: &str,
    token: Option<&str>,
    redirect: &str,
    has_files: bool,
    js: bool,
    custom_class: Option<&str>,
) -> String {
    let mut classes = String::from("stoke-form");
    if let Some(extra) = custom_class.map(str::trim).filter(|s| !s.is_empty()) {
        classes.push(' ');
        classes.push_str(extra);
    }
    let enctype_attr = if has_files {
        " enctype=\"multipart/form-data\""
    } else {
        ""
    };
    let js_attr = if js {
        " data-stoke-form-js=\"true\""
    } else {
        ""
    };

    let mut html = format!(
        "<form method=\"post\" action=\"{}\" class=\"{}\"{enctype_attr} data-stoke-form=\"{}\" data-stoke-token-url=\"{}\"{js_attr} novalidate>",
        escape_html_attr(action),
        escape_html_attr(&classes),
        escape_html_attr(&form.handle),
        escape_html_attr(token_url),
    );
    html.push('\n');
    if let Some(sig) = token {
        let _ = writeln!(
            html,
            "<input type=\"hidden\" name=\"_stoke_form_sig\" value=\"{}\">",
            escape_html_attr(sig)
        );
    } else {
        html.push_str("<input type=\"hidden\" name=\"_stoke_form_sig\" value=\"\">\n");
    }
    if !redirect.trim().is_empty()
        && redirect.starts_with('/')
        && !redirect.starts_with("//")
        && !redirect.contains('\\')
        && !redirect.chars().any(char::is_control)
    {
        let _ = writeln!(
            html,
            "<input type=\"hidden\" name=\"_stoke_redirect\" value=\"{}\">",
            escape_html_attr(redirect)
        );
    }
    html
}

fn build_honeypot_html(form: &FormConfig) -> String {
    if !form.spam.honeypot_enabled {
        return String::new();
    }
    let field_name = escape_html_attr(&form.spam.honeypot_field);
    format!(
        "<div class=\"stoke-form-hp\" aria-hidden=\"true\" style=\"position:absolute;left:-10000px;top:auto;width:1px;height:1px;overflow:hidden;\"><label for=\"stoke_hp_{field_name}\">Leave this field empty</label><input id=\"stoke_hp_{field_name}\" type=\"text\" name=\"{field_name}\" value=\"\" tabindex=\"-1\" autocomplete=\"off\"></div>\n"
    )
}

fn build_captcha_html(
    form: &FormConfig,
    signer: &dyn FormTokenSigner,
    static_export: bool,
) -> String {
    match form.spam.captcha.provider {
        CaptchaProvider::None => String::new(),
        CaptchaProvider::Turnstile => {
            let site_key = form
                .spam
                .captcha
                .site_key_env
                .as_deref()
                .and_then(|env_var| signer.resolve_captcha_site_key(env_var))
                .unwrap_or_default();
            if site_key.is_empty() {
                return String::new();
            }
            format!(
                "<div class=\"stoke-form-captcha\" data-stoke-captcha=\"turnstile\"><div class=\"cf-turnstile\" data-sitekey=\"{}\"></div><script src=\"https://challenges.cloudflare.com/turnstile/v0/api.js\" async defer></script></div>\n",
                escape_html_attr(&site_key)
            )
        }
        CaptchaProvider::Hcaptcha => {
            let site_key = form
                .spam
                .captcha
                .site_key_env
                .as_deref()
                .and_then(|env_var| signer.resolve_captcha_site_key(env_var))
                .unwrap_or_default();
            if site_key.is_empty() {
                return String::new();
            }
            format!(
                "<div class=\"stoke-form-captcha\" data-stoke-captcha=\"hcaptcha\"><div class=\"h-captcha\" data-sitekey=\"{}\"></div><script src=\"https://js.hcaptcha.com/1/api.js\" async defer></script></div>\n",
                escape_html_attr(&site_key)
            )
        }
        CaptchaProvider::Altcha => {
            let challenge_json = if static_export {
                String::new()
            } else {
                signer
                    .generate_altcha_challenge_json(
                        &form.handle,
                        form.spam.captcha.secret_key_env.as_deref(),
                    )
                    .unwrap_or_default()
            };
            format!(
                "<div class=\"stoke-form-captcha\" data-stoke-captcha=\"altcha\" data-stoke-altcha-challenge=\"{}\"><input type=\"hidden\" name=\"altcha\" value=\"\"></div>\n",
                escape_html_attr(&challenge_json)
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_complete_form_html(
    form: &FormConfig,
    action: &str,
    token_url: &str,
    token: Option<&str>,
    redirect: &str,
    has_files: bool,
    js: bool,
    emit_js: bool,
    custom_class: Option<&str>,
    custom_submit: Option<&str>,
    flash: Option<&FormFlashState>,
    fields_html: &str,
    honeypot_html: &str,
    captcha_html: &str,
) -> String {
    let mut html = build_form_open_tag(
        form,
        action,
        token_url,
        token,
        redirect,
        has_files,
        js,
        custom_class,
    );

    if let Some(f) = flash {
        let role = if f.status == "error" { "alert" } else { "status" };
        let cls = if f.status == "error" {
            "stoke-form-banner stoke-form-banner--error"
        } else {
            "stoke-form-banner stoke-form-banner--success"
        };
        if !f.message.trim().is_empty() {
            let _ = writeln!(
                html,
                "<div class=\"{cls}\" role=\"{role}\" aria-live=\"polite\">{}</div>",
                escape_html_text(&f.message)
            );
        }
    } else {
        html.push_str("<div class=\"stoke-form-banner\" role=\"status\" aria-live=\"polite\" hidden></div>\n");
    }

    html.push_str(honeypot_html);
    html.push_str("<div class=\"stoke-form-grid\">\n");
    html.push_str(fields_html);
    html.push_str("</div>\n");
    html.push_str(captcha_html);

    let submit_label = custom_submit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&form.submit_label);
    let _ = writeln!(
        html,
        "<div class=\"stoke-form-actions\"><button type=\"submit\" class=\"stoke-form-submit\">{}</button></div>",
        escape_html_text(submit_label)
    );
    html.push_str("</form>");
    if emit_js {
        let _ = write!(
            html,
            "\n<script src=\"{STOKE_FORMS_JS_URL}\" defer></script>"
        );
    }
    html
}

fn build_fields_html(
    graph: &ContentGraph,
    form: &FormConfig,
    blueprint: Option<&Blueprint>,
    flash: Option<&FormFlashState>,
    _signer: &dyn FormTokenSigner,
) -> String {
    let Some(bp) = blueprint else {
        return String::new();
    };
    let Ok(items) = bp.resolve_layout_items(&graph.fieldsets, &graph.blocks) else {
        return String::new();
    };

    let mut out = String::new();
    for item in items {
        match item {
            ResolvedLayoutItem::Presentation { item: pres, .. } => {
                let cond_attrs = condition_data_attrs(
                    pres.show_when.as_ref(),
                    pres.hide_when.as_ref(),
                );
                let width_cls = width_grid_class(pres.width);
                match pres.presentation {
                    PresentationKind::Heading => {
                        let lvl = pres.level.unwrap_or(2).clamp(2, 4);
                        let text = escape_html_text(pres.text.as_deref().unwrap_or(""));
                        let _ = writeln!(
                            out,
                            "<div class=\"stoke-form-item stoke-form-pres-heading {width_cls}\"{cond_attrs}><h{lvl}>{text}</h{lvl}></div>"
                        );
                    }
                    PresentationKind::Paragraph => {
                        let text = escape_html_text(pres.text.as_deref().unwrap_or(""));
                        let _ = writeln!(
                            out,
                            "<div class=\"stoke-form-item stoke-form-pres-paragraph {width_cls}\"{cond_attrs}><p>{text}</p></div>"
                        );
                    }
                    PresentationKind::Divider => {
                        let _ = writeln!(
                            out,
                            "<div class=\"stoke-form-item stoke-form-pres-divider {width_cls}\"{cond_attrs}><hr></div>"
                        );
                    }
                    PresentationKind::Spacer => {
                        let _ = writeln!(
                            out,
                            "<div class=\"stoke-form-item stoke-form-pres-spacer {width_cls}\" aria-hidden=\"true\"{cond_attrs}></div>"
                        );
                    }
                }
            }
            ResolvedLayoutItem::Field(resolved) => {
                render_field_html(&mut out, &form.handle, &resolved.field, None, None, flash);
            }
        }
    }
    out
}

fn render_field_html(
    out: &mut String,
    form_handle: &str,
    field: &FieldDefinition,
    name_prefix: Option<&str>,
    error_prefix: Option<&str>,
    flash: Option<&FormFlashState>,
) {
    let input_name = match name_prefix {
        Some(prefix) => format!("{prefix}[{}]", field.handle),
        None => field.handle.clone(),
    };
    let error_key = match error_prefix {
        Some(prefix) => format!("{prefix}.{}", field.handle),
        None => field.handle.clone(),
    };
    let field_id = format!(
        "stoke-field-{}-{}",
        form_handle,
        error_key.replace('.', "-")
    );
    let err_id = format!("stoke-err-{}-{}", form_handle, error_key.replace('.', "-"));
    let help_id = format!("stoke-help-{}-{}", form_handle, error_key.replace('.', "-"));

    let errors = flash
        .and_then(|f| f.errors.get(&error_key))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let has_error = !errors.is_empty();
    let old_val = flash.and_then(|f| lookup_old_value(&f.old, &error_key));

    // Hidden input skips wrapper chrome (canonical `input_type: "hidden"` or legacy `hidden: true`).
    if field.field_type == FieldType::Text
        && (field.config.get("input_type").and_then(JsonValue::as_str) == Some("hidden")
            || field.config.get("hidden").and_then(JsonValue::as_bool) == Some(true))
    {
        let val_str = old_value_as_string(old_val)
            .or_else(|| field.default.as_ref().and_then(field_value_to_simple_string))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            escape_html_attr(&input_name),
            escape_html_attr(&val_str)
        );
        return;
    }

    let width_cls = width_grid_class(field.width);
    let cond_attrs = condition_data_attrs(field.show_when.as_ref(), field.hide_when.as_ref());
    let is_required = field.required
        || field
            .validate
            .iter()
            .any(|r| matches!(r, ValidationRule::Required | ValidationRule::Accepted));
    let label_text = if field.display.trim().is_empty() {
        field.handle.as_str()
    } else {
        field.display.as_str()
    };
    let instructions = field
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut describedby = Vec::new();
    if instructions.is_some() {
        describedby.push(help_id.as_str());
    }
    if has_error {
        describedby.push(err_id.as_str());
    }
    let aria_desc = if describedby.is_empty() {
        String::new()
    } else {
        format!(" aria-describedby=\"{}\"", escape_html_attr(&describedby.join(" ")))
    };
    let aria_invalid = if has_error {
        " aria-invalid=\"true\""
    } else {
        ""
    };
    let req_attr = if is_required { " required" } else { "" };
    let err_cls = if has_error { " stoke-field--error" } else { "" };

    let _ = writeln!(
        out,
        "<div class=\"stoke-form-item stoke-field stoke-field--{} {width_cls}{err_cls}\" data-stoke-field=\"{}\"{cond_attrs}>",
        field.field_type.as_str(),
        escape_html_attr(&error_key)
    );

    let req_mark = if is_required {
        " <span class=\"stoke-req\" aria-hidden=\"true\">*</span>"
    } else {
        " <span class=\"stoke-opt\">(optional)</span>"
    };

    match field.field_type {
        FieldType::Text => {
            let input_type = match field
                .config
                .get("input_type")
                .and_then(JsonValue::as_str)
            {
                Some("email") => "email",
                Some("tel") => "tel",
                Some("url") => "url",
                _ => "text",
            };
            let placeholder = field
                .config
                .get("placeholder")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let autocomplete = field
                .config
                .get("autocomplete")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let val_str = old_value_as_string(old_val)
                .or_else(|| field.default.as_ref().and_then(field_value_to_simple_string))
                .unwrap_or_default();
            let phone_attr = if input_type == "tel"
                && field
                    .config
                    .get("international")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false)
            {
                let country = field
                    .config
                    .get("default_country")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("US");
                format!(
                    " data-stoke-phone=\"true\" data-default-country=\"{}\"",
                    escape_html_attr(country)
                )
            } else {
                String::new()
            };
            let ph_attr = if placeholder.is_empty() {
                String::new()
            } else {
                format!(" placeholder=\"{}\"", escape_html_attr(placeholder))
            };
            let ac_attr = if autocomplete.is_empty() {
                String::new()
            } else {
                format!(" autocomplete=\"{}\"", escape_html_attr(autocomplete))
            };

            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                escape_html_text(label_text)
            );
            let _ = writeln!(
                out,
                "  <input class=\"stoke-input\" id=\"{field_id}\" type=\"{input_type}\" name=\"{}\" value=\"{}\"{ph_attr}{ac_attr}{phone_attr}{req_attr}{aria_invalid}{aria_desc}>",
                escape_html_attr(&input_name),
                escape_html_attr(&val_str)
            );
        }
        FieldType::Textarea => {
            let rows = field
                .config
                .get("rows")
                .and_then(JsonValue::as_u64)
                .unwrap_or(4)
                .clamp(2, 20);
            let placeholder = field
                .config
                .get("placeholder")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let ph_attr = if placeholder.is_empty() {
                String::new()
            } else {
                format!(" placeholder=\"{}\"", escape_html_attr(placeholder))
            };
            let val_str = old_value_as_string(old_val)
                .or_else(|| field.default.as_ref().and_then(field_value_to_simple_string))
                .unwrap_or_default();

            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                escape_html_text(label_text)
            );
            let _ = writeln!(
                out,
                "  <textarea class=\"stoke-textarea\" id=\"{field_id}\" name=\"{}\" rows=\"{rows}\"{ph_attr}{req_attr}{aria_invalid}{aria_desc}>{}</textarea>",
                escape_html_attr(&input_name),
                escape_html_text(&val_str)
            );
        }
        FieldType::Number => {
            let display = field
                .config
                .get("display")
                .and_then(JsonValue::as_str)
                .unwrap_or("number");
            let val_str = old_value_as_string(old_val)
                .or_else(|| field.default.as_ref().and_then(field_value_to_simple_string))
                .unwrap_or_default();
            if matches!(display, "rating" | "scale") {
                let min_v = field
                    .config
                    .get("min")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(1);
                let max_v = field
                    .config
                    .get("max")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(if display == "rating" { 5 } else { 10 })
                    .min(min_v.saturating_add(20));
                let _ = writeln!(
                    out,
                    "  <fieldset class=\"stoke-fieldset stoke-fieldset--{display}\"{aria_desc}>"
                );
                let _ = writeln!(
                    out,
                    "    <legend class=\"stoke-label\">{}{req_mark}</legend>",
                    escape_html_text(label_text)
                );
                out.push_str("    <div class=\"stoke-scale-group\">\n");
                for n in min_v..=max_v {
                    let n_str = n.to_string();
                    let checked = if val_str == n_str { " checked" } else { "" };
                    let opt_id = format!("{field_id}-{n}");
                    let _ = writeln!(
                        out,
                        "      <label class=\"stoke-scale-option\" for=\"{opt_id}\"><input id=\"{opt_id}\" type=\"radio\" name=\"{}\" value=\"{n_str}\"{checked}{req_attr}><span>{n_str}</span></label>",
                        escape_html_attr(&input_name)
                    );
                }
                out.push_str("    </div>\n  </fieldset>\n");
            } else {
                let min_attr = field
                    .config
                    .get("min")
                    .and_then(JsonValue::as_f64)
                    .map(|v| format!(" min=\"{v}\""))
                    .unwrap_or_default();
                let max_attr = field
                    .config
                    .get("max")
                    .and_then(JsonValue::as_f64)
                    .map(|v| format!(" max=\"{v}\""))
                    .unwrap_or_default();
                let step_attr = field
                    .config
                    .get("step")
                    .and_then(JsonValue::as_f64)
                    .map(|v| format!(" step=\"{v}\""))
                    .unwrap_or_else(|| {
                        if field.config.get("integer").and_then(JsonValue::as_bool) == Some(true) {
                            " step=\"1\"".to_owned()
                        } else {
                            " step=\"any\"".to_owned()
                        }
                    });
                let prefix = field
                    .config
                    .get("prefix")
                    .or_else(|| field.config.get("currency"))
                    .and_then(JsonValue::as_str);

                let _ = writeln!(
                    out,
                    "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                    escape_html_text(label_text)
                );
                if let Some(pref) = prefix.filter(|s| !s.is_empty()) {
                    let _ = writeln!(
                        out,
                        "  <div class=\"stoke-input-affix\"><span class=\"stoke-affix\">{}</span><input class=\"stoke-input\" id=\"{field_id}\" type=\"number\" name=\"{}\" value=\"{}\"{min_attr}{max_attr}{step_attr}{req_attr}{aria_invalid}{aria_desc}></div>",
                        escape_html_text(pref),
                        escape_html_attr(&input_name),
                        escape_html_attr(&val_str)
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "  <input class=\"stoke-input\" id=\"{field_id}\" type=\"number\" name=\"{}\" value=\"{}\"{min_attr}{max_attr}{step_attr}{req_attr}{aria_invalid}{aria_desc}>",
                        escape_html_attr(&input_name),
                        escape_html_attr(&val_str)
                    );
                }
            }
        }
        FieldType::Date => {
            let mode = field
                .config
                .get("mode")
                .and_then(JsonValue::as_str)
                .unwrap_or("single");
            let time_enabled = field
                .config
                .get("time_enabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let input_type = if time_enabled { "datetime-local" } else { "date" };
            let val_str = old_value_as_string(old_val).unwrap_or_default();
            if mode == "range" {
                let (start_v, end_v) = val_str.split_once("..").unwrap_or((val_str.as_str(), ""));
                let _ = writeln!(
                    out,
                    "  <fieldset class=\"stoke-fieldset\"{aria_desc}><legend class=\"stoke-label\">{}{req_mark}</legend><div class=\"stoke-date-range\"><input class=\"stoke-input\" type=\"{input_type}\" name=\"{}_start\" value=\"{}\" aria-label=\"{} start\"{req_attr}><input class=\"stoke-input\" type=\"{input_type}\" name=\"{}_end\" value=\"{}\" aria-label=\"{} end\"{req_attr}></div></fieldset>",
                    escape_html_text(label_text),
                    escape_html_attr(&input_name),
                    escape_html_attr(start_v),
                    escape_html_attr(label_text),
                    escape_html_attr(&input_name),
                    escape_html_attr(end_v),
                    escape_html_attr(label_text),
                );
            } else {
                let _ = writeln!(
                    out,
                    "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                    escape_html_text(label_text)
                );
                let _ = writeln!(
                    out,
                    "  <input class=\"stoke-input\" id=\"{field_id}\" type=\"{input_type}\" name=\"{}\" value=\"{}\"{req_attr}{aria_invalid}{aria_desc}>",
                    escape_html_attr(&input_name),
                    escape_html_attr(&val_str)
                );
            }
        }
        FieldType::Time => {
            let val_str = old_value_as_string(old_val).unwrap_or_default();
            let min_attr = field
                .config
                .get("min_time")
                .and_then(JsonValue::as_str)
                .map(|v| format!(" min=\"{}\"", escape_html_attr(v)))
                .unwrap_or_default();
            let max_attr = field
                .config
                .get("max_time")
                .and_then(JsonValue::as_str)
                .map(|v| format!(" max=\"{}\"", escape_html_attr(v)))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                escape_html_text(label_text)
            );
            let _ = writeln!(
                out,
                "  <input class=\"stoke-input\" id=\"{field_id}\" type=\"time\" name=\"{}\" value=\"{}\"{min_attr}{max_attr}{req_attr}{aria_invalid}{aria_desc}>",
                escape_html_attr(&input_name),
                escape_html_attr(&val_str)
            );
        }
        FieldType::Color => {
            let val_str = old_value_as_string(old_val).unwrap_or_else(|| "#1b1b1f".to_owned());
            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                escape_html_text(label_text)
            );
            let _ = writeln!(
                out,
                "  <input class=\"stoke-input stoke-input--color\" id=\"{field_id}\" type=\"color\" name=\"{}\" value=\"{}\"{req_attr}{aria_invalid}{aria_desc}>",
                escape_html_attr(&input_name),
                escape_html_attr(&val_str)
            );
        }
        FieldType::Select => {
            let options = extract_field_options(field);
            let display = field
                .config
                .get("display")
                .and_then(JsonValue::as_str)
                .unwrap_or("dropdown");
            let selected = old_value_as_vec(old_val);

            if display == "radio" && !field.is_multiple() {
                let _ = writeln!(
                    out,
                    "  <fieldset class=\"stoke-fieldset stoke-fieldset--radio\"{aria_desc}>"
                );
                let _ = writeln!(
                    out,
                    "    <legend class=\"stoke-label\">{}{req_mark}</legend>",
                    escape_html_text(label_text)
                );
                out.push_str("    <div class=\"stoke-radio-group\">\n");
                for (idx, (val, lbl)) in options.iter().enumerate() {
                    let checked = if selected.iter().any(|s| s == val) {
                        " checked"
                    } else {
                        ""
                    };
                    let opt_id = format!("{field_id}-{idx}");
                    let _ = writeln!(
                        out,
                        "      <label class=\"stoke-radio\" for=\"{opt_id}\"><input id=\"{opt_id}\" type=\"radio\" name=\"{}\" value=\"{}\"{checked}{req_attr}><span>{}</span></label>",
                        escape_html_attr(&input_name),
                        escape_html_attr(val),
                        escape_html_text(lbl)
                    );
                }
                out.push_str("    </div>\n  </fieldset>\n");
            } else {
                let multiple_attr = if field.is_multiple() { " multiple" } else { "" };
                let name_eff = if field.is_multiple() {
                    format!("{input_name}[]")
                } else {
                    input_name.clone()
                };
                let combo_attr = if display == "combobox" {
                    " data-stoke-combobox=\"true\""
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                    escape_html_text(label_text)
                );
                let _ = writeln!(
                    out,
                    "  <select class=\"stoke-select\" id=\"{field_id}\" name=\"{}\"{multiple_attr}{combo_attr}{req_attr}{aria_invalid}{aria_desc}>",
                    escape_html_attr(&name_eff)
                );
                if !field.is_multiple() {
                    out.push_str("    <option value=\"\">Select an option...</option>\n");
                }
                for (val, lbl) in &options {
                    let sel = if selected.iter().any(|s| s == val) {
                        " selected"
                    } else {
                        ""
                    };
                    let _ = writeln!(
                        out,
                        "    <option value=\"{}\"{sel}>{}</option>",
                        escape_html_attr(val),
                        escape_html_text(lbl)
                    );
                }
                out.push_str("  </select>\n");
            }
        }
        FieldType::Checkboxes => {
            let options = extract_field_options(field);
            let selected = old_value_as_vec(old_val);
            let is_ranking = field
                .config
                .get("display")
                .and_then(JsonValue::as_str)
                == Some("ranking");
            let rank_attr = if is_ranking {
                " data-stoke-ranking=\"true\""
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  <fieldset class=\"stoke-fieldset stoke-fieldset--checkboxes\"{rank_attr}{aria_desc}>"
            );
            let _ = writeln!(
                out,
                "    <legend class=\"stoke-label\">{}{req_mark}</legend>",
                escape_html_text(label_text)
            );
            out.push_str("    <div class=\"stoke-checkbox-group\">\n");
            for (idx, (val, lbl)) in options.iter().enumerate() {
                let checked = if selected.iter().any(|s| s == val) {
                    " checked"
                } else {
                    ""
                };
                let opt_id = format!("{field_id}-{idx}");
                let _ = writeln!(
                    out,
                    "      <label class=\"stoke-checkbox\" for=\"{opt_id}\"><input id=\"{opt_id}\" type=\"checkbox\" name=\"{}[]\" value=\"{}\"{checked}><span>{}</span></label>",
                    escape_html_attr(&input_name),
                    escape_html_attr(val),
                    escape_html_text(lbl)
                );
            }
            out.push_str("    </div>\n  </fieldset>\n");
        }
        FieldType::Toggle => {
            let display = field
                .config
                .get("display")
                .and_then(JsonValue::as_str)
                .unwrap_or("switch");
            let is_checked = old_value_as_bool(old_val)
                .or(match field.default.as_ref() {
                    Some(FieldValue::Bool(b)) => Some(*b),
                    _ => None,
                })
                .unwrap_or(false);
            if display == "yes_no" {
                let _ = writeln!(
                    out,
                    "  <fieldset class=\"stoke-fieldset stoke-fieldset--radio\"{aria_desc}><legend class=\"stoke-label\">{}{req_mark}</legend><div class=\"stoke-radio-group\"><label class=\"stoke-radio\"><input type=\"radio\" name=\"{}\" value=\"true\"{}><span>Yes</span></label><label class=\"stoke-radio\"><input type=\"radio\" name=\"{}\" value=\"false\"{}><span>No</span></label></div></fieldset>",
                    escape_html_text(label_text),
                    escape_html_attr(&input_name),
                    if is_checked { " checked" } else { "" },
                    escape_html_attr(&input_name),
                    if !is_checked && old_val.is_some() { " checked" } else { "" },
                );
            } else {
                let consent_html = field
                    .config
                    .get("consent_markdown")
                    .or_else(|| field.config.get("consent_text"))
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(|md| render_markdown(md).html);
                let checked_attr = if is_checked { " checked" } else { "" };
                let text_inner = match consent_html {
                    Some(rendered_md) => {
                        let req_star = if is_required {
                            " <span class=\"stoke-req\" aria-hidden=\"true\">*</span>"
                        } else {
                            ""
                        };
                        format!("<span class=\"stoke-consent-copy\">{rendered_md}{req_star}</span>")
                    }
                    None => format!("<span>{}{req_mark}</span>", escape_html_text(label_text)),
                };
                let _ = writeln!(
                    out,
                    "  <label class=\"stoke-checkbox stoke-checkbox--toggle\" for=\"{field_id}\"><input id=\"{field_id}\" type=\"checkbox\" name=\"{}\" value=\"true\"{checked_attr}{req_attr}{aria_invalid}{aria_desc}>{text_inner}</label>",
                    escape_html_attr(&input_name)
                );
            }
        }
        FieldType::File => {
            let multi = field.is_multiple();
            let multi_attr = if multi { " multiple" } else { "" };
            let name_eff = if multi {
                format!("{input_name}[]")
            } else {
                input_name.clone()
            };
            let accept = build_file_accept_attr(field);
            let accept_attr = if accept.is_empty() {
                String::new()
            } else {
                format!(" accept=\"{}\"", escape_html_attr(&accept))
            };
            let hint = build_file_hint(field);

            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label>",
                escape_html_text(label_text)
            );
            let _ = writeln!(
                out,
                "  <div class=\"stoke-dropzone\" data-stoke-dropzone=\"true\"><label class=\"stoke-dropzone-btn\" for=\"{field_id}\"><svg width=\"14\" height=\"14\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48\"/></svg><span>Choose a file</span></label><span class=\"stoke-dropzone-sub\">or drop it here</span><span class=\"stoke-dropzone-hint\">{}</span><input class=\"stoke-file-input\" id=\"{field_id}\" type=\"file\" name=\"{}\"{multi_attr}{accept_attr}{req_attr}{aria_invalid}{aria_desc}></div>",
                escape_html_text(&hint),
                escape_html_attr(&name_eff)
            );
        }
        FieldType::Group => {
            let _ = writeln!(
                out,
                "  <fieldset class=\"stoke-fieldset stoke-fieldset--group\"><legend class=\"stoke-label\">{}</legend><div class=\"stoke-form-grid\">",
                escape_html_text(label_text)
            );
            for child in &extract_group_children(field) {
                render_field_html(
                    out,
                    form_handle,
                    child,
                    Some(&input_name),
                    Some(&error_key),
                    flash,
                );
            }
            out.push_str("  </div></fieldset>\n");
        }
        // Admin-only fieldtypes are barred from form blueprints; fall back safely to text input.
        _ => {
            let _ = writeln!(
                out,
                "  <label class=\"stoke-label\" for=\"{field_id}\">{}{req_mark}</label><input class=\"stoke-input\" id=\"{field_id}\" type=\"text\" name=\"{}\"{req_attr}{aria_invalid}{aria_desc}>",
                escape_html_text(label_text),
                escape_html_attr(&input_name)
            );
        }
    }

    if let Some(help) = instructions {
        let _ = writeln!(
            out,
            "  <p class=\"stoke-help\" id=\"{help_id}\">{}</p>",
            escape_html_text(help)
        );
    }
    if has_error {
        let msg = escape_html_text(&errors[0]);
        let _ = writeln!(
            out,
            "  <p class=\"stoke-field-error\" id=\"{err_id}\" role=\"alert\"><svg width=\"14\" height=\"14\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><circle cx=\"12\" cy=\"12\" r=\"10\"/><line x1=\"12\" y1=\"8\" x2=\"12\" y2=\"12\"/><line x1=\"12\" y1=\"16\" x2=\"12.01\" y2=\"16\"/></svg><span>{msg}</span></p>"
        );
    } else {
        let _ = writeln!(
            out,
            "  <p class=\"stoke-field-error\" id=\"{err_id}\" role=\"alert\" hidden></p>"
        );
    }

    out.push_str("</div>\n");
}

fn width_grid_class(width: u8) -> &'static str {
    match width {
        25 => "stoke-col-3",
        33 => "stoke-col-4",
        50 => "stoke-col-6",
        66 => "stoke-col-8",
        75 => "stoke-col-9",
        _ => "stoke-col-12",
    }
}

fn condition_data_attrs(
    show_when: Option<&stoke_core::schema::ConditionExpr>,
    hide_when: Option<&stoke_core::schema::ConditionExpr>,
) -> String {
    let mut out = String::new();
    if let Some(cond) = show_when
        && let Ok(json_str) = serde_json::to_string(cond)
    {
        let _ = write!(
            out,
            " data-stoke-show-when=\"{}\"",
            escape_html_attr(&json_str)
        );
    }
    if let Some(cond) = hide_when
        && let Ok(json_str) = serde_json::to_string(cond)
    {
        let _ = write!(
            out,
            " data-stoke-hide-when=\"{}\"",
            escape_html_attr(&json_str)
        );
    }
    out
}

fn extract_field_options(field: &FieldDefinition) -> Vec<(String, String)> {
    let mut opts = Vec::new();
    let Some(raw) = field.config.get("options") else {
        return opts;
    };
    if let Some(arr) = raw.as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                opts.push((s.to_owned(), s.to_owned()));
            } else if let Some(obj) = item.as_object() {
                let value = obj
                    .get("value")
                    .or_else(|| obj.get("key"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("display"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or(value);
                if !value.is_empty() {
                    opts.push((value.to_owned(), label.to_owned()));
                }
            }
        }
    } else if let Some(obj) = raw.as_object() {
        for (k, v) in obj {
            let label = v.as_str().unwrap_or(k.as_str());
            opts.push((k.clone(), label.to_owned()));
        }
    }
    opts
}

fn build_file_accept_attr(field: &FieldDefinition) -> String {
    let mut parts = Vec::new();
    if let Some(exts) = field
        .config
        .get("allowed_extensions")
        .and_then(JsonValue::as_array)
    {
        for ext in exts.iter().filter_map(JsonValue::as_str) {
            let clean = ext.trim().trim_start_matches('.');
            if !clean.is_empty() {
                parts.push(format!(".{clean}"));
            }
        }
    }
    if let Some(mimes) = field
        .config
        .get("allowed_mimes")
        .and_then(JsonValue::as_array)
    {
        for mime in mimes.iter().filter_map(JsonValue::as_str) {
            let clean = mime.trim();
            if !clean.is_empty() {
                parts.push(clean.to_owned());
            }
        }
    }
    parts.join(",")
}

fn build_file_hint(field: &FieldDefinition) -> String {
    let exts: Vec<String> = field
        .config
        .get("allowed_extensions")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(|s| s.trim().trim_start_matches('.').to_ascii_uppercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let max_mb_str = match field.config.get("max_size_mb").and_then(JsonValue::as_f64) {
        Some(v) if v.is_finite() && v > 0.0 => {
            if (v - v.round()).abs() < f64::EPSILON {
                format!("{}", v.round() as u64)
            } else {
                format!("{v:.1}")
            }
        }
        _ => "10".to_owned(),
    };
    if exts.is_empty() {
        format!("Up to {max_mb_str} MB")
    } else if exts.len() == 2 {
        format!("{} or {}, up to {max_mb_str} MB", exts[0], exts[1])
    } else {
        format!("{}, up to {max_mb_str} MB", exts.join(", "))
    }
}

fn lookup_old_value<'a>(
    old: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Option<&'a JsonValue> {
    if let Some(v) = old.get(key) {
        return Some(v);
    }
    let mut parts = key.split('.');
    let first = parts.next()?;
    let mut cur = old.get(first)?;
    for seg in parts {
        cur = cur.get(seg)?;
    }
    Some(cur)
}

fn old_value_as_string(val: Option<&JsonValue>) -> Option<String> {
    val.and_then(json_to_simple_string)
}

fn field_value_to_simple_string(v: &FieldValue) -> Option<String> {
    match v {
        FieldValue::String(s) => Some(s.clone()),
        FieldValue::Integer(n) => Some(n.to_string()),
        FieldValue::Float(f) => Some(f.to_string()),
        FieldValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn json_to_simple_string(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn old_value_as_vec(val: Option<&JsonValue>) -> Vec<String> {
    match val {
        Some(JsonValue::Array(arr)) => arr.iter().filter_map(json_to_simple_string).collect(),
        Some(other) => json_to_simple_string(other).into_iter().collect(),
        None => Vec::new(),
    }
}

fn old_value_as_bool(val: Option<&JsonValue>) -> Option<bool> {
    match val {
        Some(JsonValue::Bool(b)) => Some(*b),
        Some(JsonValue::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

// =============================================================================
// Automagic Standalone Page Renderer (Paraframe F13: `frame:bvfnjrh69t`)
// =============================================================================

/// Inputs for rendering the built-in Automagic standalone page (`GET /f/{handle}`).
#[derive(Debug, Clone)]
pub struct AutomagicRenderParams<'a> {
    pub form: &'a FormConfig,
    pub brand_name: &'a str,
    pub site_locale: &'a str,
    pub runtime_status: FormRuntimeStatus,
    pub login_required_blocked: bool,
    pub login_url: &'a str,
    pub form_html: &'a str,
    pub flash: Option<&'a FormFlashState>,
}

/// Renders the standalone distraction-free Automagic Form HTML document matching Paraframe `F13`
/// (`frame:bvfnjrh69t`): calm `#FAFAFB` backdrop, centered `600px` white card (`1px solid #E4E4E8`,
/// `12px` radius, `32px` padding), brand monogram lockup, accessible AA form controls, Coral active
/// states, Ink submit button, and quiet `"Powered by {brand_name}"` footer.
#[must_use]
pub fn render_automagic_page_html(params: &AutomagicRenderParams<'_>) -> String {
    let form = params.form;
    let brand = params.brand_name.trim();
    let monogram: String = brand
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase();
    let monogram = if monogram.is_empty() {
        "ST".to_owned()
    } else {
        monogram
    };

    let page_title = form
        .automagic
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&form.title);
    let intro = form
        .automagic
        .intro
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(form.description.as_deref().filter(|s| !s.trim().is_empty()));

    let accent = form
        .automagic
        .brand_accent
        .as_deref()
        .filter(|s| is_safe_hex_color(s))
        .unwrap_or("#FF5A4D");

    let robots_meta = if form.automagic.noindex {
        "<meta name=\"robots\" content=\"noindex, nofollow\">\n"
    } else {
        ""
    };

    let is_thank_you = params
        .flash
        .is_some_and(|f| f.form == form.handle && f.status == "success");

    let card_body = if is_thank_you {
        let ty_title = form
            .automagic
            .thank_you_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Submission received");
        let ty_msg = params
            .flash
            .map(|f| f.message.as_str())
            .filter(|s| !s.trim().is_empty())
            .or(form.automagic.thank_you_message.as_deref())
            .unwrap_or("Thank you. Your response has been recorded.");
        format!(
            "<div class=\"stoke-state-box\" role=\"status\"><div class=\"stoke-state-icon stoke-state-icon--ok\" aria-hidden=\"true\"><svg width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M20 6 9 17l-5-5\"/></svg></div><h1>{}</h1><p class=\"stoke-intro\">{}</p></div>",
            escape_html_text(ty_title),
            escape_html_text(ty_msg)
        )
    } else if params.login_required_blocked {
        format!(
            "<div class=\"stoke-state-box\" role=\"status\"><h1>{}</h1><p class=\"stoke-intro\">Please sign in to submit this form.</p><a class=\"stoke-form-submit stoke-btn-link\" href=\"{}\">Sign in</a></div>",
            escape_html_text(page_title),
            escape_html_attr(params.login_url)
        )
    } else if params.runtime_status != FormRuntimeStatus::Open {
        let state_msg = match params.runtime_status {
            FormRuntimeStatus::Scheduled => "This form is not open yet. Please check back soon.",
            FormRuntimeStatus::LimitReached => form
                .limits
                .limit_reached_message
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("This form has reached its maximum number of responses."),
            FormRuntimeStatus::Closed => form
                .automagic
                .closed_message
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("This form is no longer accepting responses."),
            FormRuntimeStatus::Open => "",
        };
        format!(
            "<div class=\"stoke-state-box\" role=\"status\"><h1>{}</h1><p class=\"stoke-intro\">{}</p></div>",
            escape_html_text(page_title),
            escape_html_text(state_msg)
        )
    } else {
        let intro_html = intro
            .map(|text| format!("<p class=\"stoke-intro\">{}</p>", escape_html_text(text)))
            .unwrap_or_default();
        format!(
            "<h1>{}</h1>{intro_html}<p class=\"stoke-req-note\">Required fields are marked *</p>{}",
            escape_html_text(page_title),
            params.form_html
        )
    };

    let lang = if params.site_locale.trim().is_empty() {
        "en"
    } else {
        params.site_locale.trim()
    };

    format!(
        r#"<!doctype html>
<html lang="{lang_attr}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  {robots_meta}<title>{title_esc} — {brand_esc}</title>
  <style>
    :root {{
      --sf-bg: #FAFAFB;
      --sf-surface: #FFFFFF;
      --sf-subtle: #F2F2F4;
      --sf-ink: #1B1B1F;
      --sf-ink-hover: #3A3A42;
      --sf-secondary: #56565F;
      --sf-muted: #6B6B75;
      --sf-border: #E4E4E8;
      --sf-input-border: #B8B8C2;
      --sf-accent: {accent};
      --sf-danger: #A8123A;
      --sf-danger-bg: #FBE9EF;
      --sf-ok: #047857;
      --sf-ok-bg: #ECFDF5;
    }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      min-height: 100vh;
      background: var(--sf-bg);
      color: var(--sf-ink);
      font-family: Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      font-size: 14px;
      line-height: 1.5;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      padding: 28px 16px;
    }}
    .stoke-card {{
      width: 100%;
      max-width: 600px;
      background: var(--sf-surface);
      border: 1px solid var(--sf-border);
      border-radius: 12px;
      padding: 32px;
    }}
    .stoke-brand {{
      display: inline-flex;
      align-items: center;
      gap: 10px;
      margin-bottom: 18px;
    }}
    .stoke-monogram {{
      width: 28px;
      height: 28px;
      border-radius: 6px;
      background: var(--sf-subtle);
      color: var(--sf-ink);
      font-size: 11px;
      font-weight: 700;
      letter-spacing: 0.02em;
      display: inline-flex;
      align-items: center;
      justify-content: center;
    }}
    .stoke-brand-name {{
      font-size: 13px;
      font-weight: 600;
      color: var(--sf-ink);
    }}
    h1 {{
      margin: 0 0 8px;
      font-size: 24px;
      font-weight: 700;
      letter-spacing: -0.02em;
      line-height: 1.25;
    }}
    .stoke-intro {{
      margin: 0 0 10px;
      color: var(--sf-secondary);
      font-size: 14px;
    }}
    .stoke-req-note {{
      margin: 0 0 20px;
      color: var(--sf-muted);
      font-size: 12px;
      font-style: italic;
    }}
    .stoke-form-grid {{
      display: grid;
      grid-template-columns: repeat(12, minmax(0, 1fr));
      gap: 16px 14px;
    }}
    .stoke-col-12 {{ grid-column: span 12; }}
    .stoke-col-9 {{ grid-column: span 9; }}
    .stoke-col-8 {{ grid-column: span 8; }}
    .stoke-col-6 {{ grid-column: span 6; }}
    .stoke-col-4 {{ grid-column: span 4; }}
    .stoke-col-3 {{ grid-column: span 3; }}
    @media (max-width: 560px) {{
      .stoke-card {{ padding: 22px 18px; }}
      .stoke-col-9, .stoke-col-8, .stoke-col-6, .stoke-col-4, .stoke-col-3 {{ grid-column: span 12; }}
    }}
    .stoke-label {{
      display: block;
      font-size: 13px;
      font-weight: 500;
      color: var(--sf-ink);
      margin-bottom: 6px;
    }}
    .stoke-req {{ color: var(--sf-muted); }}
    .stoke-opt {{ color: var(--sf-muted); font-weight: 400; font-size: 12px; }}
    .stoke-input, .stoke-textarea, .stoke-select {{
      width: 100%;
      border: 1px solid var(--sf-input-border);
      border-radius: 6px;
      background: var(--sf-surface);
      color: var(--sf-ink);
      font: inherit;
      padding: 8px 11px;
      transition: border-color 120ms ease;
    }}
    .stoke-input, .stoke-select {{ height: 38px; }}
    .stoke-textarea {{ resize: vertical; min-height: 92px; }}
    .stoke-input:focus, .stoke-textarea:focus, .stoke-select:focus {{
      outline: 2px solid var(--sf-ink);
      outline-offset: 2px;
      border-color: var(--sf-ink);
    }}
    .stoke-field--error .stoke-input,
    .stoke-field--error .stoke-textarea,
    .stoke-field--error .stoke-select {{
      border-color: var(--sf-danger);
    }}
    .stoke-field-error {{
      margin: 6px 0 0;
      color: var(--sf-danger);
      font-size: 12px;
      font-weight: 500;
      display: flex;
      align-items: center;
      gap: 5px;
    }}
    .stoke-field-error[hidden], .stoke-form-banner[hidden] {{ display: none; }}
    .stoke-help {{ margin: 5px 0 0; font-size: 12px; color: var(--sf-muted); }}
    .stoke-fieldset {{ border: 0; margin: 0; padding: 0; }}
    .stoke-radio-group, .stoke-checkbox-group, .stoke-scale-group {{
      display: flex;
      flex-wrap: wrap;
      gap: 10px 18px;
      margin-top: 2px;
    }}
    .stoke-radio, .stoke-checkbox, .stoke-scale-option {{
      display: inline-flex;
      align-items: flex-start;
      gap: 8px;
      font-size: 14px;
      color: var(--sf-ink);
      cursor: pointer;
    }}
    .stoke-radio input, .stoke-checkbox input, .stoke-scale-option input {{
      accent-color: var(--sf-accent);
      width: 16px;
      height: 16px;
      margin-top: 3px;
      cursor: pointer;
    }}
    .stoke-consent-copy p {{ margin: 0; display: inline; }}
    .stoke-consent-copy a {{ color: var(--sf-ink); text-decoration: underline; text-underline-offset: 2px; }}
    .stoke-dropzone {{
      position: relative;
      border: 1px dashed var(--sf-input-border);
      border-radius: 8px;
      padding: 12px 14px;
      display: flex;
      align-items: center;
      gap: 10px;
      flex-wrap: wrap;
      background: #FAFAFB;
    }}
    .stoke-dropzone-btn {{
      display: inline-flex;
      align-items: center;
      gap: 6px;
      background: var(--sf-surface);
      border: 1px solid var(--sf-border);
      border-radius: 6px;
      padding: 5px 10px;
      font-size: 13px;
      font-weight: 500;
      color: var(--sf-ink);
      cursor: pointer;
    }}
    .stoke-dropzone-sub {{ color: var(--sf-secondary); font-size: 13px; }}
    .stoke-dropzone-hint {{ margin-left: auto; color: var(--sf-muted); font-size: 12px; }}
    .stoke-file-input {{
      position: absolute;
      inset: 0;
      opacity: 0;
      cursor: pointer;
    }}
    .stoke-form-banner {{
      padding: 10px 12px;
      border-radius: 8px;
      font-size: 13px;
      margin-bottom: 16px;
    }}
    .stoke-form-banner--error {{
      background: var(--sf-danger-bg);
      color: var(--sf-danger);
      border: 1px solid #F0C2D0;
    }}
    .stoke-form-banner--success {{
      background: var(--sf-ok-bg);
      color: var(--sf-ok);
      border: 1px solid #A7F3D0;
    }}
    .stoke-form-actions {{ margin-top: 20px; }}
    .stoke-form-submit {{
      width: 100%;
      height: 40px;
      border: 0;
      border-radius: 8px;
      background: var(--sf-ink);
      color: #FFFFFF;
      font: inherit;
      font-weight: 600;
      cursor: pointer;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      text-decoration: none;
    }}
    .stoke-form-submit:hover {{ background: var(--sf-ink-hover); }}
    .stoke-form-submit:focus-visible {{ outline: 2px solid var(--sf-ink); outline-offset: 2px; }}
    .stoke-state-box {{ text-align: left; padding: 8px 0; }}
    .stoke-state-icon {{
      width: 36px;
      height: 36px;
      border-radius: 999px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      margin-bottom: 12px;
    }}
    .stoke-state-icon--ok {{ background: var(--sf-ok-bg); color: var(--sf-ok); }}
    .stoke-footer {{
      margin-top: 16px;
      font-size: 12px;
      color: var(--sf-muted);
    }}
  </style>
</head>
<body>
  <main class="stoke-card">
    <div class="stoke-brand">
      <span class="stoke-monogram" aria-hidden="true">{monogram_esc}</span>
      <span class="stoke-brand-name">{brand_esc}</span>
    </div>
    {card_body}
  </main>
  <footer class="stoke-footer">Powered by {brand_esc}</footer>
</body>
</html>
"#,
        lang_attr = escape_html_attr(lang),
        title_esc = escape_html_text(page_title),
        brand_esc = escape_html_text(brand),
        monogram_esc = escape_html_text(&monogram),
    )
}

fn is_safe_hex_color(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(hex) = trimmed.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stoke_core::config::StokeConfig;
    use stoke_core::models::FormStarterPreset;
    use stoke_core::store::ContentStore;
    use tempfile::TempDir;

    use crate::engine::TemplateEngine;

    #[tokio::test]
    async fn renders_wcag_zero_js_form_with_flash_errors_and_old_values() {
        let dir = TempDir::new().unwrap();
        let store = ContentStore::open(dir.path(), StokeConfig::default()).await.unwrap();
        let (form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        store.create_form(form, bp).await.unwrap();

        let tpl_dir = dir.path().join("templates");
        std::fs::create_dir_all(&tpl_dir).unwrap();
        std::fs::write(tpl_dir.join("page.html"), r#"{{ form("contact") }}"#).unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let mut errors = BTreeMap::new();
        errors.insert(
            "email".to_owned(),
            vec!["Enter a valid email address.".to_owned()],
        );
        let mut old = BTreeMap::new();
        old.insert("name".to_owned(), json!("Clara Osei"));
        old.insert("email".to_owned(), json!("clara@studiokind"));

        let scope = RenderScope::new(store.load(), "default", "/contact").with_form_flash(
            FormFlashState {
                form: "contact".to_owned(),
                status: "error".to_owned(),
                message: "Please correct the highlighted fields.".to_owned(),
                submission_id: None,
                errors,
                old,
            },
        );

        let html = engine
            .render_with_graph("page.html", Value::from_serialize(json!({})), scope)
            .unwrap();
        assert!(html.contains(r#"action="/forms/contact""#));
        assert!(html.contains(r#"value="Clara Osei""#));
        assert!(html.contains(r#"aria-invalid="true""#));
        assert!(html.contains("Enter a valid email address."));
        assert!(html.contains(r#"name="_hp_website""#));
        assert!(!html.contains(STOKE_FORMS_JS_URL));
    }
}
