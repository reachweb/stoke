//! Role-Based Access Control (RBAC) route middleware for Stoke Control Panel routes (`T4.3`).
//!
//! Enforces fail-closed permission checks using [`User::can`] against optional route-scoped
//! parameters (e.g., collection `{handle}`) and renders `Errors/Forbidden` (`403 Forbidden`,
//! matching Paraframe `frame:hl73lfm6qf`) for Inertia/browser visits or JSON `403` for API callers.

use laravel::http::{
    IntoResponse, Method, Middleware, Next, Redirect, Request, Response, StatusCode,
};
use laravel::inertia::props;

use crate::app::is_inertia_request;
use crate::http::errors::{cp_json_error, cp_json_error_with};
use crate::http::handlers::cp::shared::{project_shared_user, resolve_stoke_config};
use crate::models::User;

/// Session key storing a validated same-origin relative intended URL before login redirect.
pub const CP_INTENDED_SESSION_KEY: &str = "stoke.cp.intended";

fn cp_url(cp_prefix: &str, suffix: &str) -> String {
    let base = cp_prefix.trim_end_matches('/');
    if suffix.is_empty() || suffix == "/" {
        if base.is_empty() {
            "/".to_owned()
        } else {
            base.to_owned()
        }
    } else {
        format!("{base}/{}", suffix.trim_start_matches('/'))
    }
}

/// Validates that an intended redirect target is a strict same-origin relative path under
/// `cp_prefix` (blocking open redirects such as `//evil.com`, `https://evil.com`, or backslashes).
#[must_use]
pub fn sanitize_cp_intended_url(raw: &str, cp_prefix: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }

    let base = cp_prefix.trim_end_matches('/');
    let path_only = trimmed.split(['?', '#']).next().unwrap_or("");
    if !base.is_empty()
        && path_only != base
        && !path_only.starts_with(&format!("{base}/"))
    {
        return None;
    }

    // Never bounce back to auth endpoints after login.
    let login_path = format!("{base}/login");
    let setup_path = format!("{base}/setup");
    if path_only == login_path || path_only == setup_path {
        return None;
    }

    Some(trimmed.to_owned())
}

/// Fail-closed Control Panel session authentication middleware (`T4.3`).
///
/// Scoped to `/cp/*` without using global `#[laravel::auth::page]` inventory registration so
/// isolated public/smoke test applications never panic on unmounted CP handlers.
/// - JSON/API callers (`Accept: application/json`, non-Inertia) receive `401 Unauthorized`.
/// - Browser/Inertia guests have their safe relative GET path saved in session and are
///   redirected to `{cp_prefix}/login`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpAuthenticate;

impl Middleware for CpAuthenticate {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if request.authenticated().await? {
            return Ok(next.run(request).await);
        }

        let is_inertia = is_inertia_request(&request);
        if (request.wants_json() || request.expects_json()) && !is_inertia {
            return Ok(cp_json_error(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Authentication is required.",
            ));
        }

        let config = resolve_stoke_config().await;
        if let Ok(session) = request.session() {
            // Preserve flashed messages (e.g. session-expired CSRF notices) across the redirect to `/login`.
            session.reflash();
            if *request.method() == Method::GET
                && let Some(path_and_query) = request.uri().path_and_query()
                && let Some(safe) =
                    sanitize_cp_intended_url(path_and_query.as_str(), &config.brand.cp_prefix)
            {
                session.put(CP_INTENDED_SESSION_KEY, safe);
            }
        }

        Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "login")).into_response())
    }
}

/// Guest-only Control Panel middleware redirecting signed-in users away from `/cp/login` and
/// `/cp/setup` to `{cp_prefix}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpRedirectIfAuthenticated;

impl Middleware for CpRedirectIfAuthenticated {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if !request.authenticated().await? {
            return Ok(next.run(request).await);
        }

        if let Ok(session) = request.session() {
            session.reflash();
        }
        let config = resolve_stoke_config().await;
        Ok(Redirect::to(cp_url(&config.brand.cp_prefix, "")).into_response())
    }
}

/// Fail-closed RBAC middleware checking `User::can(permission, scope)` on Control Panel routes.
#[derive(Debug, Clone)]
pub struct RequirePermission {
    permission: &'static str,
    alt_permissions: &'static [&'static str],
    scope_param: Option<&'static str>,
    resource: &'static str,
    permission_label: Option<&'static str>,
    locked_section: Option<&'static str>,
}

impl RequirePermission {
    /// Creates a new [`RequirePermission`] middleware requiring `permission` (e.g., `"blueprints.manage"`).
    #[must_use]
    pub const fn new(permission: &'static str) -> Self {
        Self {
            permission,
            alt_permissions: &[],
            scope_param: None,
            resource: "this area",
            permission_label: None,
            locked_section: None,
        }
    }

    /// Grants access if the user holds the primary permission OR any listed alternative permission.
    #[must_use]
    pub const fn or_permissions(mut self, permissions: &'static [&'static str]) -> Self {
        self.alt_permissions = permissions;
        self
    }

    /// Reads an optional permission scope (such as a collection handle) from route parameter `param`.
    #[must_use]
    pub const fn scope_param(mut self, param: &'static str) -> Self {
        self.scope_param = Some(param);
        self
    }

    /// Sets the human-readable resource name displayed on the 403 Forbidden screen (e.g., `"Blueprints"`).
    #[must_use]
    pub const fn resource(mut self, resource: &'static str) -> Self {
        self.resource = resource;
        self
    }

    /// Sets an optional friendly permission phrase shown in 403 copy (e.g., `"manage blueprints"`).
    #[must_use]
    pub const fn permission_label(mut self, label: &'static str) -> Self {
        self.permission_label = Some(label);
        self
    }

    /// Sets the Studio Rail navigation key to highlight as locked on the 403 screen.
    #[must_use]
    pub const fn locked_section(mut self, section: &'static str) -> Self {
        self.locked_section = Some(section);
        self
    }
}

impl Middleware for RequirePermission {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(user): Option<User> = request.user().await? else {
            // Fail closed when unauthenticated.
            let is_inertia = request.header("x-inertia").is_some();
            if (request.wants_json() || request.expects_json()) && !is_inertia {
                return Ok(cp_json_error(
                    StatusCode::UNAUTHORIZED,
                    "unauthenticated",
                    "Authentication is required.",
                ));
            }
            let config = resolve_stoke_config().await;
            let login_url = cp_url(&config.brand.cp_prefix, "login");
            return Ok(Redirect::to(login_url).into_response());
        };

        let scope = self.scope_param.and_then(|param_name| {
            request
                .current_route()
                .and_then(|route| route.param(param_name))
                .map(str::to_owned)
        });

        let mut allowed = user.can(self.permission, scope.as_deref()).await?;
        if !allowed {
            for alt in self.alt_permissions {
                if user.can(alt, scope.as_deref()).await? {
                    allowed = true;
                    break;
                }
            }
        }
        if allowed {
            return Ok(next.run(request).await);
        }

        let effective_permission = match scope.as_deref() {
            Some(s) => format!("{}:{s}", self.permission),
            None => self.permission.to_owned(),
        };
        let friendly_label = self
            .permission_label
            .map(str::to_owned)
            .unwrap_or_else(|| self.permission.replace(['.', '_'], " "));

        let is_inertia = request.header("x-inertia").is_some();
        if (request.wants_json() || request.expects_json()) && !is_inertia {
            let mut extra = serde_json::Map::new();
            extra.insert(
                "permission".to_owned(),
                serde_json::Value::String(effective_permission),
            );
            extra.insert(
                "resource".to_owned(),
                serde_json::Value::String(self.resource.to_owned()),
            );
            return Ok(cp_json_error_with(
                StatusCode::FORBIDDEN,
                "forbidden",
                format!("You do not have permission to access {}.", self.resource),
                extra,
            ));
        }

        if let Some(inertia) = request.inertia() {
            let shared_user = project_shared_user(&user).await;
            let config = resolve_stoke_config().await;
            let cp_prefix = config.brand.cp_prefix.clone();

            let page = inertia
                .render(
                    "Errors/Forbidden",
                    props! {
                        resource => self.resource,
                        permission => effective_permission,
                        permissionLabel => friendly_label,
                        roleSummary => shared_user.primary_role,
                        backUrl => cp_prefix,
                        backLabel => "Home",
                        lockedSection => self.locked_section,
                    },
                )
                .with_status(StatusCode::FORBIDDEN);
            return Ok(page.into_response());
        }

        Ok((
            StatusCode::FORBIDDEN,
            format!("Forbidden: missing permission `{effective_permission}`."),
        )
            .into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_cp_intended_url;

    #[test]
    fn sanitize_cp_intended_url_allows_safe_cp_paths_and_blocks_open_redirects() {
        assert_eq!(
            sanitize_cp_intended_url("/cp", "/cp"),
            Some("/cp".to_owned())
        );
        assert_eq!(
            sanitize_cp_intended_url("/cp/collections/articles?status=draft", "/cp"),
            Some("/cp/collections/articles?status=draft".to_owned())
        );
        assert_eq!(
            sanitize_cp_intended_url("/studio/blueprints", "/studio"),
            Some("/studio/blueprints".to_owned())
        );

        for rejected in [
            "",
            "   ",
            "https://evil.example/cp",
            "//evil.example/cp",
            "/\\evil.example/cp",
            "/cp\\evil",
            "/cp\r\nSet-Cookie: a=b",
            "/cp-evil/settings",
            "/other/page",
            "/cp/login",
            "/cp/login?next=/cp",
            "/cp/setup",
        ] {
            assert_eq!(
                sanitize_cp_intended_url(rejected, "/cp"),
                None,
                "expected `{rejected}` to be rejected"
            );
        }
    }
}
