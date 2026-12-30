//! Automagic standalone public form pages (`GET /f/{handle}`, `GET /{site_prefix}/f/{handle}`).

use std::sync::Arc;

use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use minijinja::Value as MiniJinjaValue;
use serde_json::json;
use stoke_core::config::SiteConfig;
use stoke_core::models::{FormCapMode, FormConfig};
use stoke_core::store::ContentGraph;
use stoke_templates::{AutomagicRenderParams, RenderScope, SiteRouter, render_automagic_page_html};

use crate::http::handlers::forms::{append_clear_flash_cookie, current_utc, is_https_request};
use crate::http::handlers::forms::session::resolve_authenticated_user_id_readonly;
use crate::http::handlers::http_utils::extract_host;
use crate::http::handlers::public;
use crate::services::form_spam::{
    FORM_FLASH_COOKIE_NAME, extract_raw_cookie, verify_flash_cookie,
};
use crate::services::form_submissions::FormSubmissionService;
use crate::state::AppState;

const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

/// Renders the Automagic standalone public form page at `GET /f/{handle}`.
pub async fn show_automagic(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    render_automagic_response(&state, None, &handle, &request).await
}

/// Renders the multi-site prefixed Automagic standalone public form page at
/// `GET /{site_prefix}/f/{handle}`.
///
/// Only intercepts when `{site_prefix}` matches a configured site's `url_prefix`; otherwise falls
/// back transparently to `public::resolve` so normal site pages matching `/*/f/*` are never hijacked.
pub async fn show_automagic_prefixed(
    Params((site_prefix, handle)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let graph = state.content_store.load();
    let matched_site = find_site_by_prefix(&graph, &site_prefix);
    if matched_site.is_none() {
        return public::resolve(state, request).await;
    }
    render_automagic_response(&state, Some(&site_prefix), &handle, &request).await
}

async fn render_automagic_response(
    state: &AppState,
    site_prefix: Option<&str>,
    handle: &str,
    request: &Request,
) -> Response {
    let graph = state.content_store.load();
    let Some(form) = graph
        .form(handle)
        .or_else(|| graph.form_by_automagic_slug(handle))
        .cloned()
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !form.automagic.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }

    let host = extract_host(request);
    let site = resolve_site_for_automagic(&graph, host, site_prefix);
    let now = current_utc();

    let raw_flash_cookie = extract_raw_cookie(request.headers(), FORM_FLASH_COOKIE_NAME);
    let has_flash_cookie = raw_flash_cookie.is_some();
    let flash = raw_flash_cookie
        .as_deref()
        .and_then(|v| verify_flash_cookie(state.signing_key(), v, now))
        .filter(|f| f.form == form.handle);

    let login_required_blocked = if form.require_login {
        resolve_authenticated_user_id_readonly(request).await.is_none()
    } else {
        false
    };

    // Per-entry caps apply per entry, not globally across all entries on an unscoped standalone page.
    let active_count = if !matches!(
        form.limits.cap_mode,
        FormCapMode::Unlimited | FormCapMode::PerEntry
    ) {
        FormSubmissionService::count_active_in_window(&form, None, now)
            .await
            .unwrap_or(0)
    } else {
        0
    };
    let runtime_status = form.runtime_status(now, active_count);

    let current_path = request.uri().path().to_owned();
    let mut scope = RenderScope::new(Arc::clone(&graph), site.handle.clone(), current_path.clone())
        .with_now(now);
    if let Some(ref f) = flash {
        scope = scope.with_form_flash(f.clone());
    }

    let custom_tpl = form
        .automagic
        .template
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && state.templates.has_template(s))
        .or_else(|| {
            state
                .templates
                .has_template("forms/automagic.html")
                .then_some("forms/automagic.html")
        });

    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let login_url = format!("{cp_prefix}/login");

    let html = if let Some(tpl_name) = custom_tpl {
        let ctx = json!({
            "form": form,
            "site": site,
            "brand_name": state.brand_name.as_ref(),
            "runtime_status": runtime_status,
            "login_required_blocked": login_required_blocked,
            "login_url": login_url,
            "flash": flash,
        });
        match state
            .templates
            .render_with_graph(tpl_name, MiniJinjaValue::from_serialize(&ctx), scope)
        {
            Ok(rendered) => rendered,
            Err(err) => {
                tracing::error!(
                    error = %err,
                    template = %tpl_name,
                    form = %form.handle,
                    "automagic form template render failed"
                );
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    } else {
        let form_snippet = render_form_markup_for_automagic(state, &form, scope);
        render_automagic_page_html(&AutomagicRenderParams {
            form: &form,
            brand_name: &state.brand_name,
            site_locale: &site.locale,
            runtime_status,
            login_required_blocked,
            login_url: &login_url,
            form_html: &form_snippet,
            flash: flash.as_ref(),
        })
    };

    let mut resp = (StatusCode::OK, html).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Always mark standalone Automagic pages non-cacheable because they embed live signed tokens,
    // dynamic cap/schedule status, and single-use Altcha challenges.
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if form.automagic.noindex {
        headers.insert(
            HEADER_X_ROBOTS_TAG,
            HeaderValue::from_static("noindex, nofollow"),
        );
    }
    if has_flash_cookie && request.method() != laravel::http::Method::HEAD {
        append_clear_flash_cookie(headers, is_https_request(request));
    }
    resp
}

fn render_form_markup_for_automagic(
    state: &AppState,
    form: &FormConfig,
    scope: RenderScope,
) -> String {
    // Keep standalone Automagic pages Zero-JS PRG by default (`stoke-templates` still auto-emits
    // `/vendor/stoke-forms/forms.js` whenever Altcha PoW solving is configured).
    let expr = format!(r#"{{{{ form("{}") }}}}"#, form.handle);
    match state
        .templates
        .render_inline_with_graph(&expr, MiniJinjaValue::from_serialize(json!({})), scope)
    {
        Ok(rendered) => rendered,
        Err(err) => {
            tracing::warn!(
                error = %err,
                form = %form.handle,
                "failed rendering inline form markup for Automagic page"
            );
            String::new()
        }
    }
}

fn find_site_by_prefix(graph: &ContentGraph, site_prefix: &str) -> Option<SiteConfig> {
    let trimmed = site_prefix.trim();
    if trimmed.is_empty() {
        return None;
    }
    let wanted = format!("/{}", trimmed.trim_matches('/'));
    graph
        .config
        .sites
        .iter()
        .find(|s| s.url_prefix.trim_end_matches('/') == wanted)
        .cloned()
}

fn resolve_site_for_automagic(
    graph: &ContentGraph,
    host: &str,
    site_prefix: Option<&str>,
) -> SiteConfig {
    if let Some(prefix) = site_prefix
        && let Some(found) = find_site_by_prefix(graph, prefix)
    {
        return found;
    }
    let (site, _) = SiteRouter::resolve_site(graph, host, "/");
    site
}
