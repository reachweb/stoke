use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use serde_json::Value;

use crate::models::User;

/// Personal Access Token (PAT) for authenticating MCP agents over Streamable HTTP.
#[model]
pub struct McpToken {
    pub id: i64,
    pub user_id: Option<i64>,
    pub name: String,
    #[serde(skip)]
    pub token_hash: String,
    pub token_prefix: String,
    #[default]
    pub scopes: Value,
    #[default]
    pub draft_only: bool,
    #[default]
    pub rate_limit_rpm: i32,
    pub last_used_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}

impl McpToken {
    /// Extract the list of granted scope strings from the JSON `scopes` column.
    #[must_use]
    pub fn scope_list(&self) -> Vec<String> {
        self.scopes
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Check whether this token carries the requested `scope`.
    ///
    /// Supports exact matches (`"content:write"`), global wildcard (`"*"`), and namespace
    /// wildcards (`"content:*"` or `"content.*"`).
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        let requested = scope.trim();
        if requested.is_empty() {
            return false;
        }

        self.scope_list().iter().any(|granted| {
            let granted = granted.trim();
            if granted == "*" || granted == requested {
                return true;
            }
            if let Some(prefix) = granted.strip_suffix(":*") {
                return requested
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(':') && rest.len() > 1);
            }
            if let Some(prefix) = granted.strip_suffix(".*") {
                return requested
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('.') && rest.len() > 1);
            }
            false
        })
    }

    /// Check whether this token is neither revoked nor expired as of `laravel::now()`.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.is_active_at(laravel::now().timestamp())
    }

    /// Check whether this token is neither revoked nor expired at the given `now` instant.
    #[must_use]
    pub fn is_active_at(&self, now: Timestamp) -> bool {
        if self.revoked_at.is_some() {
            return false;
        }

        self.expires_at.is_none_or(|expires_at| expires_at > now)
    }
}
