//! Live Submissions Inbox handler (`GET /cp/forms/{handle}/submissions`, `F9`/`F10`/`F12`).

use std::sync::Arc;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::{self, props};
use laravel::routing::Params;
use serde_json::json;
use stoke_core::models::FormConfig;
use stoke_core::store::ContentGraph;

use crate::compat::inertia::{live_on_private, render_cp};
use crate::events::form::FormSubmitted;
use crate::http::handlers::cp::entries::{
    entry_display_title, forbidden_response, json_no_store, load_user_roles, not_found_response,
    parse_query_map, wants_json_api,
};
use crate::http::handlers::cp::form_submissions::{
    EntryScopeOptionDto, SubmissionsInboxPayloadDto, build_submission_rows, parse_date_range,
    resolve_blueprint_columns,
};
use crate::http::handlers::cp::forms::{build_workspace_header, user_can_view_submissions};
use crate::models::User;
use crate::services::form_submissions::{FormSubmissionService, SubmissionQueryParams};
use crate::state::AppState;

const DEFAULT_PER_PAGE: usize = 25;

async fn collect_entry_scope_options(
    graph: &ContentGraph,
    form: &FormConfig,
) -> Vec<EntryScopeOptionDto> {
    if !form.entry_scoped {
        return Vec::new();
    }
    let entry_ids = FormSubmissionService::distinct_entry_ids_for_form(&form.handle)
        .await
        .unwrap_or_default();
    let mut opts: Vec<EntryScopeOptionDto> = entry_ids
        .into_iter()
        .map(|eid| {
            let (title, collection) = graph
                .entries_by_id
                .get(&eid)
                .map(|e| (entry_display_title(e), e.collection.clone()))
                .unwrap_or_else(|| (eid.clone(), String::new()));
            EntryScopeOptionDto {
                id: eid,
                title,
                collection,
            }
        })
        .collect();
    opts.sort_by(|a, b| a.title.cmp(&b.title));
    opts
}

/// `GET /cp/forms/{handle}/submissions` — Live Submissions Inbox (`Forms/Submissions`, F9/F10/F12).
///
/// Binds the `inbox` prop to Reverb private channel `cp.forms.{handle}` on [`FormSubmitted`] so
/// new visitor submissions and co-editor triage changes appear in real time without manual refresh.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.view",
            Some(&handle),
            "Submissions",
            "view submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let q = parse_query_map(&request);
    let now = Utc::now();
    let tab = match q.get("tab").map(String::as_str).unwrap_or("all") {
        "unread" => "unread",
        "spam" => "spam",
        "archived" => "archived",
        _ => "all",
    }
    .to_owned();
    let search = q
        .get("q")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let entry_id = q
        .get("entry_id")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let (range_key, from_dt) = parse_date_range(q.get("range").map(String::as_str), now);
    let page = q
        .get("page")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = q
        .get("per_page")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(10, 100);

    let status_filter = match tab.as_str() {
        "unread" => Some("unread".to_owned()),
        "spam" => Some("spam".to_owned()),
        "archived" => Some("archived".to_owned()),
        _ => Some("inbox".to_owned()), // `All` excludes quarantined spam!
    };

    let (columns, _) = resolve_blueprint_columns(&graph, &form);
    let workspace = build_workspace_header(&graph, &form, &user, &roles, now).await;
    let entry_options = collect_entry_scope_options(&graph, &form).await;
    let spam_retention_days = form.privacy.spam_retention_days;

    let query_params = SubmissionQueryParams {
        form_handle: form.handle.clone(),
        status: status_filter,
        entry_id: entry_id.clone(),
        search: search.clone(),
        from: from_dt,
        to: None,
        page,
        per_page,
        offset: None,
        ids: None,
    };

    let build_inbox = {
        let graph_c = Arc::clone(&graph);
        let cols_c = columns.clone();
        let params_c = query_params.clone();
        move || {
            let graph_inner = Arc::clone(&graph_c);
            let cols_inner = cols_c.clone();
            let params_inner = params_c.clone();
            async move {
                let result = FormSubmissionService::query_submissions(params_inner)
                    .await
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                let now_live = Utc::now();
                let total_pages =
                    usize::try_from(result.total.div_ceil(result.per_page as u64))
                        .unwrap_or(1)
                        .max(1);
                let rows = build_submission_rows(result.items, &cols_inner, &graph_inner, now_live);
                Ok::<SubmissionsInboxPayloadDto, laravel::Error>(SubmissionsInboxPayloadDto {
                    items: rows,
                    total: result.total,
                    page: result.page,
                    per_page: result.per_page,
                    total_pages,
                    counts: result.counts,
                })
            }
        }
    };

    if wants_json_api(&request) {
        let inbox = build_inbox().await?;
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "columns": columns,
                "inbox": inbox,
                "filters": {
                    "tab": tab,
                    "q": search.unwrap_or_default(),
                    "entryId": entry_id.unwrap_or_default(),
                    "range": range_key,
                },
                "entryOptions": entry_options,
                "spamRetentionDays": spam_retention_days,
            }),
        ));
    }

    let live_channel = format!("cp.forms.{}", form.handle);
    let inbox_prop = live_on_private::<FormSubmitted>(inertia::defer(build_inbox), &live_channel)?;

    let filters = json!({
        "tab": tab,
        "q": search.unwrap_or_default(),
        "entryId": entry_id.unwrap_or_default(),
        "range": range_key,
    });

    Ok(render_cp(
        "Forms/Submissions",
        props! {
            workspace,
            columns,
            inbox => inbox_prop,
            filters,
            entryOptions => entry_options,
            spamRetentionDays => spam_retention_days,
        },
    )
    .into_response())
}
