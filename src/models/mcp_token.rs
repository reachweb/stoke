use std::fmt;
use std::future::Future;

use laravel::db::sqlx;
use laravel::model::{BelongsTo, ComparableTo, FillValue, model};
use laravel::time::Timestamp;
use serde_json::Value;

use crate::models::User;

/// Redacted SHA-256 hash of a Personal Access Token (PAT).
///
/// Mirrors [`laravel::auth::RememberToken`]: formats as `TokenHash([redacted])` in [`fmt::Debug`]
/// and deliberately does not implement `Serialize` or `Deserialize`, preventing accidental leaks
/// into logs, traces, or JSON/Inertia responses.
#[derive(Clone, PartialEq, Eq, laravel::Newtype)]
pub struct TokenHash(String);

impl TokenHash {
    /// Construct a [`TokenHash`] from a hash string.
    #[must_use]
    pub fn new(hash: impl Into<String>) -> Self {
        Self(hash.into())
    }

    /// Return the underlying stored token hash string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash([redacted])")
    }
}

impl AsRef<str> for TokenHash {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for TokenHash {
    fn from(hash: String) -> Self {
        Self(hash)
    }
}

impl From<&str> for TokenHash {
    fn from(hash: &str) -> Self {
        Self(hash.to_owned())
    }
}

impl<DB: sqlx::Database> sqlx::Type<DB> for TokenHash
where
    String: sqlx::Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <String as sqlx::Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <String as sqlx::Type<DB>>::compatible(ty)
    }
}

impl<'q, DB: sqlx::Database> sqlx::Encode<'q, DB> for TokenHash
where
    String: sqlx::Encode<'q, DB>,
{
    fn encode_by_ref(
        &self,
        buffer: &mut DB::ArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <String as sqlx::Encode<'q, DB>>::encode_by_ref(&self.0, buffer)
    }
}

impl<'r, DB: sqlx::Database> sqlx::Decode<'r, DB> for TokenHash
where
    String: sqlx::Decode<'r, DB>,
{
    fn decode(value: DB::ValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        <String as sqlx::Decode<'r, DB>>::decode(value).map(Self)
    }
}

macro_rules! token_hash_text_values {
    ($($text:ty),*) => { $(
        impl FillValue<TokenHash> for $text {
            fn fill(self) -> impl Future<Output = laravel::Result<TokenHash>> + Send + 'static {
                let hash = TokenHash::from(String::from(self));
                async move { Ok(hash) }
            }
        }

        impl ComparableTo<TokenHash> for $text {
            fn __typed(&self) -> Option<TokenHash> {
                Some(TokenHash::from(self.as_ref()))
            }
        }
    )* };
}

token_hash_text_values!(String, &str, &String);

/// Personal Access Token (PAT) for authenticating MCP agents over Streamable HTTP.
#[model]
pub struct McpToken {
    pub id: i64,
    pub user_id: Option<i64>,
    pub name: String,
    #[serde(skip)]
    pub token_hash: TokenHash,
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
    /// Iterate over granted scope strings from the JSON `scopes` column without allocating.
    pub fn scopes_iter(&self) -> impl Iterator<Item = &str> {
        self.scopes
            .as_array()
            .into_iter()
            .flat_map(|items| items.iter())
            .filter_map(|value| value.as_str())
    }

    /// Extract the list of granted scope strings from the JSON `scopes` column.
    #[must_use]
    pub fn scope_list(&self) -> Vec<String> {
        self.scopes_iter().map(str::to_owned).collect()
    }

    /// Check whether this token carries the requested `scope`.
    ///
    /// Supports exact matches (`"content:write"`), global wildcard (`"*"`), and namespace
    /// wildcards (`"content:*"` or `"content.*"`). Rejects empty, whitespace-containing, or
    /// malformed scope segments (such as `":*"`, `".*"`, or `"content::"`).
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        let requested = scope.trim();
        if !is_valid_scope(requested) {
            return false;
        }

        self.scopes_iter().any(|granted| {
            let granted = granted.trim();
            if granted.is_empty() {
                return false;
            }
            if granted == "*" {
                return true;
            }
            if let Some(prefix) = granted.strip_suffix(":*") {
                if prefix.is_empty() || !is_valid_scope(prefix) {
                    return false;
                }
                return requested
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix(':'))
                    .is_some_and(is_valid_scope);
            }
            if let Some(prefix) = granted.strip_suffix(".*") {
                if prefix.is_empty() || !is_valid_scope(prefix) {
                    return false;
                }
                return requested
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .is_some_and(is_valid_scope);
            }
            is_valid_scope(granted) && granted == requested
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

fn is_valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && !scope.chars().any(char::is_whitespace)
        && scope.split(':').all(|colon_part| {
            !colon_part.is_empty() && colon_part.split('.').all(|dot_part| !dot_part.is_empty())
        })
}
