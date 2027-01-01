//! Formula-injection-safe CSV and JSON submission export handlers (`F9`).

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, HeaderValue, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;

use crate::http::errors::cp_json_error;
use crate::http::handlers::cp::entries::{
    forbidden_response, load_user_roles, not_found_response, parse_query_map, record_cp_audit,
};
use crate::http::handlers::cp::form_submissions::parse_date_range;
use crate::http::handlers::cp::forms::user_can_export_submissions;
use crate::models::User;
use crate::services::form_submissions::{
    FormSubmissionError, FormSubmissionService, SubmissionQueryParams,
};
use crate::state::AppState;

fn parse_redact_pii_flag(request: &Request) -> bool {
    let q = parse_query_map(request);
    q.get("redact_pii")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn query_params_from_export_request(handle: &str, request: &Request) -> SubmissionQueryParams {
    let q = parse_query_map(request);
    let now = Utc::now();
    let status = match q.get("tab").map(String::as_str).unwrap_or("all") {
        "unread" => Some("unread".to_owned()),
        "spam" => Some("spam".to_owned()),
        "archived" => Some("archived".to_owned()),
        _ => Some("inbox".to_owned()),
    };
    let (_, from_dt) = parse_date_range(q.get("range").map(String::as_str), now);
    let ids = q
        .get("ids")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    SubmissionQueryParams {
        form_handle: handle.to_owned(),
        status,
        entry_id: q
            .get("entry_id")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        search: q
            .get("q")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        from: from_dt,
        to: None,
        page: 1,
        per_page: 100_000,
        offset: None,
        ids,
    }
}

/// `GET /cp/forms/{handle}/submissions/export.csv` — Formula-injection-safe CSV export (`F9`).
///
/// Supports optional `?redact_pii=true` (consistent with `export.json` and `stoke forms:export`).
pub async fn export_csv(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_export_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.export",
            Some(&handle),
            "Submissions",
            "export submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let redact_pii = parse_redact_pii_flag(&request);
    let params = query_params_from_export_request(&handle, &request);
    let blueprint = graph.blueprint_for_form(&form).map(|b| &**b);
    let csv = match FormSubmissionService::export_csv_with_options(
        &form,
        blueprint,
        &graph,
        params,
        redact_pii,
    )
    .await
    {
        Ok(csv) => csv,
        Err(err @ FormSubmissionError::ExportLimitExceeded { .. }) => {
            return Ok(cp_json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "export_limit_exceeded",
                err.to_string(),
            ));
        }
        Err(e) => return Err(std::io::Error::other(e.to_string()).into()),
    };

    record_cp_audit(
        &user,
        "form.submissions.export",
        Some(format!("forms/{handle}/submissions/export.csv")),
        Some(if redact_pii {
            "Exported form submissions as CSV (PII redacted)".to_owned()
        } else {
            "Exported form submissions as CSV".to_owned()
        }),
        None,
        None,
    )
    .await;

    let mut resp = (StatusCode::OK, csv).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    let cd = HeaderValue::from_str(&format!("attachment; filename=\"{handle}-submissions.csv\""))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"submissions.csv\""));
    headers.insert(CONTENT_DISPOSITION, cd);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

/// `GET /cp/forms/{handle}/submissions/export.json` — JSON export (`F9`).
pub async fn export_json(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_export_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.export",
            Some(&handle),
            "Submissions",
            "export submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let redact_pii = parse_redact_pii_flag(&request);
    let params = query_params_from_export_request(&handle, &request);
    let blueprint = graph.blueprint_for_form(&form).map(|b| &**b);
    let json_str = match FormSubmissionService::export_json_with_blueprint(
        &form,
        blueprint,
        Some(&graph),
        params,
        redact_pii,
    )
    .await
    {
        Ok(json_str) => json_str,
        Err(err @ FormSubmissionError::ExportLimitExceeded { .. }) => {
            return Ok(cp_json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "export_limit_exceeded",
                err.to_string(),
            ));
        }
        Err(e) => return Err(std::io::Error::other(e.to_string()).into()),
    };

    record_cp_audit(
        &user,
        "form.submissions.export",
        Some(format!("forms/{handle}/submissions/export.json")),
        Some(if redact_pii {
            "Exported form submissions as JSON (PII redacted)".to_owned()
        } else {
            "Exported form submissions as JSON".to_owned()
        }),
        None,
        None,
    )
    .await;

    let mut resp = (StatusCode::OK, json_str).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    let cd = HeaderValue::from_str(&format!("attachment; filename=\"{handle}-submissions.json\""))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"submissions.json\""));
    headers.insert(CONTENT_DISPOSITION, cd);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}
