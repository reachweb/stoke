use laravel::auth::{Authenticatable, RememberToken};
use laravel::hash::PasswordHash;
use laravel::model::{BelongsToMany, model};
use laravel::time::Timestamp;

use crate::models::Role;

/// Authenticated Stoke Control Panel / API user with RBAC roles.
#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    #[default]
    pub is_super_admin: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to_many(table = "user_roles")]
    pub roles: BelongsToMany<Role>,
}

impl User {
    /// Check whether this user is authorized for `permission` within an optional `scope`
    /// (such as a collection handle like `Some("articles")`).
    ///
    /// Super-admins unconditionally pass all permission checks. If `self.roles` was already
    /// eager-loaded, checks the in-memory roles without executing an extra query.
    pub async fn can(&self, permission: &str, scope: Option<&str>) -> laravel::Result<bool> {
        if self.is_super_admin {
            return Ok(true);
        }

        if let Some(loaded_roles) = self.roles.try_loaded() {
            return Ok(roles_grant(loaded_roles, permission, scope));
        }

        let roles = self.roles().get().await?;
        Ok(roles_grant(&roles, permission, scope))
    }

    /// Check whether this user has a role with the given `handle`.
    pub async fn has_role(&self, handle: &str) -> laravel::Result<bool> {
        if let Some(loaded_roles) = self.roles.try_loaded() {
            return Ok(loaded_roles.iter().any(|role| role.handle == handle));
        }

        self.roles()
            .query()
            .filter(Role::handle.eq(handle))
            .exists()
            .await
    }

    /// Pure RBAC permission pattern matcher.
    ///
    /// Supported `granted` patterns:
    /// - `"*"` — matches any permission in any scope
    /// - `"*:articles"` — matches any permission scoped to `"articles"`
    /// - `"entries.publish"` — unscoped exact match (grants across any scope)
    /// - `"entries.publish:articles"` — scoped exact match (grants only for `Some("articles")`)
    /// - `"entries.*"` — unscoped namespace wildcard (grants `"entries.view"`, `"entries.publish"`, etc. across any scope)
    /// - `"entries.*:articles"` — scoped namespace wildcard (grants `"entries.*"` only for `Some("articles")`)
    #[must_use]
    pub fn permission_matches(granted: &str, requested: &str, scope: Option<&str>) -> bool {
        let granted = granted.trim();
        let requested = requested.trim();
        if granted.is_empty() || requested.is_empty() {
            return false;
        }

        // Allow callers to pass either `("entries.publish", Some("articles"))`
        // or `("entries.publish:articles", None)`.
        let (req_action, req_scope) = match scope {
            Some(explicit_scope) => (requested, Some(explicit_scope)),
            None => split_permission_scope(requested),
        };

        let (granted_action, granted_scope) = split_permission_scope(granted);

        if !action_matches(granted_action, req_action) {
            return false;
        }

        match granted_scope {
            // Unscoped grant applies globally across any scope.
            None => true,
            // Explicit wildcard scope matches any scope.
            Some("*") => true,
            // Scoped grant requires an exact matching scope.
            Some(required_scope) => req_scope == Some(required_scope),
        }
    }
}

fn roles_grant(roles: &[Role], permission: &str, scope: Option<&str>) -> bool {
    roles.iter().any(|role| {
        role.permission_list()
            .iter()
            .any(|granted| User::permission_matches(granted, permission, scope))
    })
}

fn split_permission_scope(pattern: &str) -> (&str, Option<&str>) {
    match pattern.split_once(':') {
        Some((action, scope)) if !scope.is_empty() => (action, Some(scope)),
        _ => (pattern, None),
    }
}

fn action_matches(granted_action: &str, requested_action: &str) -> bool {
    if granted_action.is_empty() || requested_action.is_empty() {
        return false;
    }

    if granted_action == "*" || granted_action == requested_action {
        return true;
    }

    if let Some(prefix) = granted_action.strip_suffix(".*") {
        return requested_action
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.') && rest.len() > 1);
    }

    false
}
