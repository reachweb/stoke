//! Control Panel Forms Index, Create, Duplicate & Delete Handlers (`T11.6`, `F1`–`F3`).

use std::collections::HashMap;
use std::io;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::event;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::props;
use laravel::routing::Params;
use serde::Deserialize;
use serde_json::json;
use stoke_core::models::{FormCapMode, FormRuntimeStatus, FormStarterPreset, validate_form_handle};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::events::form::FormInboxUpdated;
use crate::http::handlers::cp::entries::{
    forbidden_response, format_relative_time, json_no_store, load_user_roles, not_found_response,
    parse_query_map, read_json_payload, record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::forms::{
    FormIndexRowDto, compute_active_count_for_status, map_store_error_response, public_base_url,
    read_optional_json_payload, runtime_status_slug, user_can_delete_submissions,
    user_can_manage_form, user_can_view_form, user_can_view_submissions,
    user_has_any_forms_access,
};
use crate::models::User;
use crate::services::form_submissions::{FormSubmissionCounts, FormSubmissionService};
use crate::state::AppState;

const MAX_FORM_TITLE_CHARS: usize = 120;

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

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeleteFormPayload {
    #[serde(default)]
    expected_etag: Option<String>,
}

/// `GET /cp/forms` — Forms index page (`Forms/Index`, Paraframe `F1` & `F2`).
///
/// Enforces handle-scoped RBAC inside the handler so users with `forms.view:<handle>` or
/// `submissions.view:<handle>` see only the forms they are authorized to access.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_has_any_forms_access(&user, &roles) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.view",
            None,
            "Forms",
            "view forms",
            Some("forms"),
        )
        .await);
    }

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
        let can_view_subs = user_can_view_submissions(&user, &roles, &form.handle);
        let c = if can_view_subs {
            counts_map.get(&form.handle).cloned().unwrap_or_default()
        } else {
            FormSubmissionCounts::default()
        };
        let active_in_window = compute_active_count_for_status(form, now, c.total).await;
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
            can_view_submissions: can_view_subs,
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
    } else if title.chars().count() > MAX_FORM_TITLE_CHARS {
        field_errors.push(FieldError::new(
            "title",
            format!("Form title must be at most {MAX_FORM_TITLE_CHARS} characters."),
        ));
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
        Err(err) => return map_store_error_response(err),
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
    if !user_can_manage_form(&user, &roles, Some(&handle))
        || !user_can_manage_form(&user, &roles, None)
    {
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

    let Some(new_handle) = generate_unique_duplicate_handle(&graph, &handle) else {
        return Err(to_invalid_input(
            &[FieldError::new(
                "handle",
                "Could not generate a unique duplicate handle for this form.",
            )],
            None,
        )
        .into());
    };

    let copy_suffix = " (Copy)";
    let max_title_base = MAX_FORM_TITLE_CHARS.saturating_sub(copy_suffix.chars().count());
    let base_title: String = existing.title.trim().chars().take(max_title_base).collect();

    let mut new_cfg = existing;
    new_cfg.handle = new_handle.clone();
    new_cfg.title = format!("{base_title}{copy_suffix}");
    new_cfg.blueprint = format!("forms/{new_handle}");

    let mut new_bp = existing_bp;
    new_bp.handle = new_handle.clone();
    new_bp.namespace = "forms".to_owned();
    new_bp.title = new_cfg.title.clone();

    let created = match state.content_store.create_form(new_cfg, new_bp).await {
        Ok(res) => res,
        Err(err) => return map_store_error_response(err),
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
        session.flash(
            "success",
            format!("Duplicated form as \"{}\".", created.0.title),
        );
    }
    Ok(Redirect::to(builder_url).into_response())
}

fn generate_unique_duplicate_handle(
    graph: &stoke_core::store::ContentGraph,
    handle: &str,
) -> Option<String> {
    let first_suffix = "_copy";
    let first_base_len = 64usize.saturating_sub(first_suffix.len()).min(handle.len());
    let first_candidate = format!(
        "{}{}",
        handle[..first_base_len].trim_end_matches('_'),
        first_suffix
    );
    if !graph.forms.contains_key(&first_candidate) && validate_form_handle(&first_candidate).is_ok()
    {
        return Some(first_candidate);
    }

    for suffix in 2usize..=9_999 {
        let tag = format!("_copy_{suffix}");
        let base_max = 64usize.saturating_sub(tag.len()).min(handle.len());
        let base = handle[..base_max].trim_end_matches('_');
        let candidate = if base.is_empty() {
            format!("form{tag}")
        } else {
            format!("{base}{tag}")
        };
        if !graph.forms.contains_key(&candidate) && validate_form_handle(&candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// `DELETE /cp/forms/{handle}` — Permanently delete form config, Blueprint, submissions & private uploads.
///
/// Requires `forms.manage` scoped to `handle`, AND additionally requires `submissions.delete`
/// scoped to `handle` whenever stored submissions exist for this form.
pub async fn destroy(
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

    // Enforce `submissions.delete` whenever stored submissions exist so a forms-config editor
    // without submission-deletion rights cannot silently wipe visitor submission records.
    let counts = FormSubmissionService::counts_for_form(&handle)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, form = %handle, "failed checking submission counts before delete");
            io::Error::other("Failed to verify form submissions before deletion.")
        })?;
    if (counts.total + counts.spam) > 0 && !user_can_delete_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.delete",
            Some(&handle),
            "Submissions",
            "delete stored submissions along with this form",
            Some("forms"),
        )
        .await);
    }

    let query_etag = parse_query_map(&request)
        .get("expected_etag")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let body_payload: DeleteFormPayload = read_optional_json_payload(&mut request).await?;
    let expected_etag = body_payload
        .expected_etag
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or(query_etag);

    if let Err(err) = state
        .content_store
        .delete_form(&handle, expected_etag.as_deref())
        .await
    {
        return map_store_error_response(err);
    }

    let deleted_submissions =
        FormSubmissionService::delete_all_for_form(state.form_uploads.as_ref(), &handle)
            .await
            .map_err(|err| {
                tracing::error!(
                    error = %err,
                    form = %handle,
                    "failed purging SQL submissions after deleting form flat files"
                );
                io::Error::other("Form configuration deleted, but purging submissions failed.")
            })?;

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

    let _ = event::dispatch(FormInboxUpdated {
        handle: handle.clone(),
        is_spam: false,
        updated_at: Utc::now().to_rfc3339(),
    })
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
