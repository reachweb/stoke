//! Transport-agnostic MCP authorization policy, caller context, and pure-Rust async sinks.
//!
//! Keeps `stoke-mcp` completely decoupled from web frameworks and SQLx while staying aligned
//! with `src/models/mcp_token.rs`, `src/models/audit_log.rs`, and `src/models/editorial_review.rs`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use stoke_core::config::McpConfig;
use thiserror::Error;

use crate::error::McpToolError;

/// Object-safe boxed `Send` future alias for pure-Rust async sink traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport over which an MCP request arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// Local developer CLI (`stoke mcp`) speaking JSON-RPC over `stdin`/`stdout`.
    Stdio,
    /// Authenticated remote HTTP endpoint (`/mcp`) using MCP Streamable HTTP.
    StreamableHttp,
}

impl McpTransport {
    /// Returns the canonical snake_case transport name used in audit logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
        }
    }
}

impl fmt::Display for McpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unrecognized [`McpScope`] string.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid MCP scope '{0}' (expected one of: mcp:read, mcp:write, mcp:schema, mcp:publish)")]
pub struct ParseMcpScopeError(pub String);

/// Canonical Stoke MCP authorization scopes (`R3.1` §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum McpScope {
    /// Read-only site, blueprint, content, asset, validation, and preview access.
    #[serde(rename = "mcp:read")]
    Read,
    /// Content mutation access (entries, globals, navigation).
    #[serde(rename = "mcp:write")]
    Write,
    /// Schema and template authoring access (collections, blueprints, scaffolded templates).
    #[serde(rename = "mcp:schema")]
    Schema,
    /// Permission to publish content directly without automatic draft downgrade.
    #[serde(rename = "mcp:publish")]
    Publish,
}

impl McpScope {
    /// All four canonical Stoke MCP scopes.
    pub const ALL_SCOPES: [Self; 4] = [Self::Read, Self::Schema, Self::Write, Self::Publish];

    /// Returns the canonical wire scope string (`"mcp:read"`, `"mcp:write"`, etc.).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "mcp:read",
            Self::Write => "mcp:write",
            Self::Schema => "mcp:schema",
            Self::Publish => "mcp:publish",
        }
    }
}

impl fmt::Display for McpScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for McpScope {
    type Err = ParseMcpScopeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "mcp:read" => Ok(Self::Read),
            "mcp:write" => Ok(Self::Write),
            "mcp:schema" => Ok(Self::Schema),
            "mcp:publish" => Ok(Self::Publish),
            other => Err(ParseMcpScopeError(other.to_owned())),
        }
    }
}

/// Server-wide MCP safety policy derived from `config/stoke.yaml` and CLI flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPolicy {
    /// Blocks all non-read scopes regardless of caller grants (`stoke mcp --read-only`).
    pub read_only: bool,
    /// Forces content writes into draft/review workflows (`stoke mcp --draft-only` or config).
    pub draft_only_policy: bool,
}

impl McpPolicy {
    /// Builds an [`McpPolicy`] from [`McpConfig`] plus optional CLI `--read-only` / `--draft-only` flags.
    #[must_use]
    pub const fn from_config(cfg: &McpConfig, read_only: bool, draft_only_flag: bool) -> Self {
        Self {
            read_only,
            draft_only_policy: draft_only_flag || cfg.draft_only_policy,
        }
    }
}

/// Authenticated caller identity & permissions attached to an MCP request.
///
/// Over Streamable HTTP, middleware attaches this to `http::request::Parts.extensions`.
/// Over `stdio`, [`crate::server::StokeMcpServer::resolve_caller`] falls back to `default_caller`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallerContext {
    /// Actor category recorded in audit logs (typically `"mcp_agent"`).
    pub actor_type: String,
    /// Stable caller identifier (e.g., `"local_stdio"` or `"mcp_token:<id>"`).
    pub actor_id: String,
    /// Database `mcp_tokens.id` for Streamable HTTP Bearer PAT callers (`None` on `stdio`).
    pub token_id: Option<i64>,
    /// Optional owning `users.id` associated with the PAT (`None` on `stdio`).
    pub user_id: Option<i64>,
    /// Transport used for this call (`stdio` or `streamable_http`).
    pub transport: McpTransport,
    /// Granted scope strings (e.g., `["mcp:read", "mcp:write"]` or wildcard `"mcp:*"`).
    pub scopes: Vec<String>,
    /// Whether this caller is restricted to draft/review mutations only.
    pub draft_only: bool,
}

impl McpCallerContext {
    /// Constructs the default local `stdio` caller context derived from [`McpPolicy`] (`R3.1` §3).
    ///
    /// - `policy.read_only`: `[mcp:read]`, `draft_only: true`
    /// - `policy.draft_only_policy`: `[mcp:read, mcp:schema, mcp:write]`, `draft_only: true`
    /// - default: `[mcp:read, mcp:schema, mcp:write, mcp:publish]`, `draft_only: false`
    #[must_use]
    pub fn local_stdio(policy: &McpPolicy) -> Self {
        let (scopes, draft_only) = if policy.read_only {
            (vec![McpScope::Read.as_str().to_owned()], true)
        } else if policy.draft_only_policy {
            (
                vec![
                    McpScope::Read.as_str().to_owned(),
                    McpScope::Schema.as_str().to_owned(),
                    McpScope::Write.as_str().to_owned(),
                ],
                true,
            )
        } else {
            (
                McpScope::ALL_SCOPES
                    .iter()
                    .map(|scope| scope.as_str().to_owned())
                    .collect(),
                false,
            )
        };

        Self {
            actor_type: "mcp_agent".to_owned(),
            actor_id: "local_stdio".to_owned(),
            token_id: None,
            user_id: None,
            transport: McpTransport::Stdio,
            scopes,
            draft_only,
        }
    }

    /// Constructs a fail-closed unauthenticated Streamable HTTP caller context with zero scopes.
    ///
    /// Used whenever a Streamable HTTP request lacks an authenticated [`McpCallerContext`]
    /// extension so HTTP handlers never fall back to local `stdio` privileges.
    #[must_use]
    pub fn unauthenticated_http() -> Self {
        Self {
            actor_type: "mcp_agent".to_owned(),
            actor_id: "unauthenticated_http".to_owned(),
            token_id: None,
            user_id: None,
            transport: McpTransport::StreamableHttp,
            scopes: Vec::new(),
            draft_only: true,
        }
    }

    /// Constructs a Streamable HTTP caller context from an authenticated Personal Access Token.
    #[must_use]
    pub fn from_token(
        token_id: i64,
        user_id: Option<i64>,
        actor_id: impl Into<String>,
        scopes: Vec<String>,
        draft_only: bool,
    ) -> Self {
        Self {
            actor_type: "mcp_agent".to_owned(),
            actor_id: actor_id.into(),
            token_id: Some(token_id),
            user_id,
            transport: McpTransport::StreamableHttp,
            scopes,
            draft_only,
        }
    }

    /// Checks whether this caller holds `scope`.
    ///
    /// Supports exact matches (`"mcp:write"`), global wildcard (`"*"`), and namespace wildcards
    /// (`"mcp:*"` or `"mcp.*"`). Mirrors the exact malformed-scope guards in `src/models/mcp_token.rs`
    /// (rejecting empty, whitespace-containing, or malformed segments such as `":*"`, `".*"`, or `"mcp::"`).
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        let requested = scope.trim();
        if !is_valid_scope(requested) {
            return false;
        }

        self.scopes.iter().any(|granted| {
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

    /// Returns `true` if the caller or active server policy enforces draft-only mutations.
    #[must_use]
    pub const fn effective_draft_only(&self, policy: &McpPolicy) -> bool {
        self.draft_only || policy.read_only || policy.draft_only_policy
    }

    /// Returns `true` only when the caller holds `mcp:publish` AND neither caller nor server
    /// enforces read-only or draft-only mode.
    #[must_use]
    pub fn can_publish(&self, policy: &McpPolicy) -> bool {
        !self.effective_draft_only(policy) && self.has_scope(McpScope::Publish.as_str())
    }

    /// Enforces `required` scope against both server `policy` and caller grants.
    ///
    /// - Blocks all non-read scopes when `policy.read_only` is `true` ([`UNAUTHORIZED_SCOPE`]).
    /// - Blocks [`McpScope::Publish`] when draft-only policy is active ([`DRAFT_POLICY_ENFORCED`]).
    /// - Blocks any caller lacking `required` ([`UNAUTHORIZED_SCOPE`]).
    pub fn require_scope(
        &self,
        policy: &McpPolicy,
        required: McpScope,
    ) -> Result<(), McpToolError> {
        if policy.read_only && required != McpScope::Read {
            return Err(McpToolError::unauthorized_scope(format!(
                "MCP server is running in read-only mode; scope '{}' is not permitted.",
                required.as_str()
            )));
        }

        if required == McpScope::Publish && self.effective_draft_only(policy) {
            return Err(McpToolError::draft_policy_enforced(
                "Draft-only policy is active; direct publishing ('mcp:publish') is not permitted.",
            ));
        }

        if !self.has_scope(required.as_str()) {
            return Err(McpToolError::unauthorized_scope(format!(
                "Caller '{}' lacks required scope '{}'.",
                self.actor_id,
                required.as_str()
            )));
        }

        Ok(())
    }
}

fn is_valid_scope(scope: &str) -> bool {
    !scope.is_empty()
        && !scope.chars().any(char::is_whitespace)
        && scope.split(':').all(|colon_part| {
            !colon_part.is_empty() && colon_part.split('.').all(|dot_part| !dot_part.is_empty())
        })
}

/// Audit event DTO aligned 1-to-1 with `src/models/audit_log.rs::AuditLog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuditRecord {
    /// Actor category (e.g., `"mcp_agent"`).
    pub actor_type: String,
    /// Optional actor identifier (e.g., `"local_stdio"` or `"mcp_token:42"`).
    pub actor_id: Option<String>,
    /// Optional transport label (`"stdio"` or `"streamable_http"`).
    pub transport: Option<String>,
    /// Canonical audit action name (e.g., `"mcp.tool.upsert_entry"`).
    pub action: String,
    /// Optional workspace-relative target path or resource URI.
    pub target_path: Option<String>,
    /// Every workspace-relative file the call wrote or removed (empty for reads, refusals, and
    /// no-op writes), so the host can commit them together.
    #[serde(default)]
    pub changed_files: Vec<String>,
    /// Optional human-readable diff or operation summary.
    pub diff_summary: Option<String>,
    /// Optional BLAKE3 content hash prior to mutation.
    pub before_hash: Option<String>,
    /// Optional BLAKE3 content hash after mutation.
    pub after_hash: Option<String>,
    /// Outcome label (e.g., `"ok"`, `"denied"`, `"error"`).
    pub outcome: String,
    /// Optional execution duration in milliseconds.
    pub duration_ms: Option<i64>,
    /// UTC timestamp when the audit event was recorded.
    pub created_at: DateTime<Utc>,
}

impl McpAuditRecord {
    /// Creates an [`McpAuditRecord`] pre-populated with caller metadata and `Utc::now()`.
    #[must_use]
    pub fn for_caller(
        caller: &McpCallerContext,
        action: impl Into<String>,
        outcome: impl Into<String>,
    ) -> Self {
        Self {
            actor_type: caller.actor_type.clone(),
            actor_id: Some(caller.actor_id.clone()),
            transport: Some(caller.transport.as_str().to_owned()),
            action: action.into(),
            target_path: None,
            changed_files: Vec::new(),
            diff_summary: None,
            before_hash: None,
            after_hash: None,
            outcome: outcome.into(),
            duration_ms: None,
            created_at: Utc::now(),
        }
    }
}

/// Object-safe pure-Rust async sink for persisting MCP audit records.
pub trait McpAuditSink: Send + Sync {
    /// Records a single MCP audit event.
    fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>>;
}

/// Default no-op [`McpAuditSink`] used in unit tests and standalone CLI setups without a DB sink.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAuditSink;

impl McpAuditSink for NoopAuditSink {
    fn record<'a>(&'a self, _event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Request DTO aligned with `src/models/editorial_review.rs::EditorialReview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorialReviewRequest {
    /// Unique identifier of the entry submitted for review.
    pub entry_id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional authoring `users.id`.
    pub author_id: Option<i64>,
    /// Optional reviewer notes (e.g., draft-policy auto-downgrade reason).
    pub notes: Option<String>,
    /// Optional pre-mutation BLAKE3 ETag when modifying an existing entry (`T5.7`).
    #[serde(default)]
    pub before_etag: Option<String>,
    /// Optional pre-mutation serialized YAML/Markdown snapshot when modifying an existing entry (`T5.7`).
    #[serde(default)]
    pub before_snapshot: Option<String>,
}

/// Receipt returned by [`EditorialReviewSink::submit_for_review`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorialReviewReceipt {
    /// Persisted `editorial_reviews.id`, or `None` when using [`NoopEditorialReviewSink`].
    pub review_id: Option<i64>,
    /// Resulting review status (e.g., `"in_review"`).
    pub status: String,
}

/// Object-safe pure-Rust async sink for creating editorial review records when draft policy applies.
pub trait EditorialReviewSink: Send + Sync {
    /// Submits a content entry for editorial review.
    fn submit_for_review<'a>(
        &'a self,
        request: EditorialReviewRequest,
    ) -> BoxFuture<'a, Result<EditorialReviewReceipt, String>>;
}

/// Default no-op [`EditorialReviewSink`] returning an in-memory `"in_review"` receipt.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEditorialReviewSink;

impl EditorialReviewSink for NoopEditorialReviewSink {
    fn submit_for_review<'a>(
        &'a self,
        _request: EditorialReviewRequest,
    ) -> BoxFuture<'a, Result<EditorialReviewReceipt, String>> {
        Box::pin(async {
            Ok(EditorialReviewReceipt {
                review_id: None,
                status: "in_review".to_owned(),
            })
        })
    }
}

/// Request DTO for staging an asset metadata mutation when draft-only policy applies (`T10.1`).
///
/// Mirrors the `ai_proposals` (`kind = "alt_text"`) host schema while keeping `stoke-mcp`
/// completely free of web-framework and SQL dependencies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetMetaReviewRequest {
    /// Normalized asset-relative POSIX path (e.g., `"heroes/banner.png"`).
    pub path: String,
    /// Optional replacement alt text.
    pub alt: Option<String>,
    /// Optional replacement editorial caption.
    pub caption: Option<String>,
    /// Optional replacement photographer / attribution credit.
    pub credit: Option<String>,
    /// Optional replacement normalized focal point `[x, y]` in `0.0..=1.0`.
    pub focal_point: Option<[f32; 2]>,
    /// Whether to explicitly clear `alt`.
    pub clear_alt: bool,
    /// Whether to explicitly clear `caption`.
    pub clear_caption: bool,
    /// Whether to explicitly clear `credit`.
    pub clear_credit: bool,
    /// Optional BLAKE3 sidecar ETag verified at staging time for conflict detection on approval.
    pub expected_etag: Option<String>,
    /// Stable caller identifier (e.g., `"local_stdio"` or `"mcp_token:4"`).
    pub actor_id: String,
    /// Actor category (typically `"mcp_agent"`).
    pub actor_type: String,
    /// Optional owning `users.id` associated with the PAT (`None` on `stdio`).
    pub user_id: Option<i64>,
    /// Optional human-readable notes or commit summary.
    pub notes: Option<String>,
}

/// Receipt returned by [`AssetMetaReviewSink::stage_asset_meta`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMetaReviewReceipt {
    /// Persisted `ai_proposals.id`, or `None` for in-memory / mock sinks.
    pub proposal_id: Option<i64>,
    /// Resulting proposal lifecycle status (typically `"pending"`).
    pub status: String,
}

/// Object-safe pure-Rust async sink for staging asset metadata mutations (`update_asset_meta`)
/// into human approval workflows when draft-only policy is active or `mcp:publish` is missing.
pub trait AssetMetaReviewSink: Send + Sync {
    /// Stages an asset metadata update for approval without mutating `.meta/*.yaml` on disk.
    fn stage_asset_meta<'a>(
        &'a self,
        request: AssetMetaReviewRequest,
    ) -> BoxFuture<'a, Result<AssetMetaReviewReceipt, String>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{DRAFT_POLICY_ENFORCED, UNAUTHORIZED_SCOPE};

    #[test]
    fn scope_display_and_from_str_roundtrip() {
        for scope in McpScope::ALL_SCOPES {
            let wire = scope.as_str();
            assert_eq!(scope.to_string(), wire);
            assert_eq!(wire.parse::<McpScope>().expect("valid scope"), scope);
        }

        assert!("  mcp:read  ".parse::<McpScope>().is_ok());
        assert!("mcp:admin".parse::<McpScope>().is_err());
        assert!("".parse::<McpScope>().is_err());
    }

    #[test]
    fn transport_as_str_matches_audit_convention() {
        assert_eq!(McpTransport::Stdio.as_str(), "stdio");
        assert_eq!(McpTransport::Stdio.to_string(), "stdio");
        assert_eq!(McpTransport::StreamableHttp.as_str(), "streamable_http");
        assert_eq!(McpTransport::StreamableHttp.to_string(), "streamable_http");
    }

    #[test]
    fn policy_from_config_and_local_stdio_scope_matrix() {
        let mut cfg = McpConfig::default();
        assert!(!cfg.draft_only_policy);

        // Default: all 4 scopes, draft_only = false
        let default_policy = McpPolicy::from_config(&cfg, false, false);
        assert!(!default_policy.read_only);
        assert!(!default_policy.draft_only_policy);
        let default_caller = McpCallerContext::local_stdio(&default_policy);
        assert_eq!(default_caller.transport, McpTransport::Stdio);
        assert!(!default_caller.draft_only);
        assert!(!default_caller.effective_draft_only(&default_policy));
        for scope in McpScope::ALL_SCOPES {
            assert!(default_caller.has_scope(scope.as_str()));
            assert!(default_caller.require_scope(&default_policy, scope).is_ok());
        }

        // --read-only: [mcp:read] + draft_only = true
        let ro_policy = McpPolicy::from_config(&cfg, true, false);
        assert!(ro_policy.read_only);
        let ro_caller = McpCallerContext::local_stdio(&ro_policy);
        assert_eq!(ro_caller.scopes, vec!["mcp:read"]);
        assert!(ro_caller.draft_only);
        assert!(ro_caller.effective_draft_only(&ro_policy));
        assert!(ro_caller.require_scope(&ro_policy, McpScope::Read).is_ok());
        for forbidden in [McpScope::Write, McpScope::Schema, McpScope::Publish] {
            let err = ro_caller
                .require_scope(&ro_policy, forbidden)
                .expect_err("read-only must block mutations");
            assert_eq!(err.code(), UNAUTHORIZED_SCOPE);
        }

        // --draft-only flag: [mcp:read, mcp:schema, mcp:write] + draft_only = true
        let draft_policy = McpPolicy::from_config(&cfg, false, true);
        assert!(!draft_policy.read_only);
        assert!(draft_policy.draft_only_policy);
        let draft_caller = McpCallerContext::local_stdio(&draft_policy);
        assert!(draft_caller.draft_only);
        assert!(draft_caller.effective_draft_only(&draft_policy));
        assert!(draft_caller.has_scope("mcp:read"));
        assert!(draft_caller.has_scope("mcp:schema"));
        assert!(draft_caller.has_scope("mcp:write"));
        assert!(!draft_caller.has_scope("mcp:publish"));

        // config.draft_only_policy = true also activates draft-only mode
        cfg.draft_only_policy = true;
        let cfg_draft_policy = McpPolicy::from_config(&cfg, false, false);
        assert!(cfg_draft_policy.draft_only_policy);
        let cfg_draft_caller = McpCallerContext::local_stdio(&cfg_draft_policy);
        assert!(cfg_draft_caller.draft_only);
        assert!(!cfg_draft_caller.has_scope("mcp:publish"));
    }

    #[test]
    fn has_scope_supports_wildcards_and_rejects_malformed_scopes() {
        let wildcard_all =
            McpCallerContext::from_token(1, Some(7), "mcp_token:1", vec!["*".to_owned()], false);
        assert!(wildcard_all.has_scope("mcp:read"));
        assert!(wildcard_all.has_scope("mcp:publish"));
        assert!(!wildcard_all.has_scope(""));
        assert!(!wildcard_all.has_scope("mcp::read"));
        assert!(!wildcard_all.has_scope("mcp: read"));

        let colon_ns = McpCallerContext::from_token(
            2,
            None,
            "mcp_token:2",
            vec!["mcp:*".to_owned()],
            false,
        );
        assert!(colon_ns.has_scope("mcp:read"));
        assert!(colon_ns.has_scope("mcp:write"));
        assert!(!colon_ns.has_scope("mcp.read"));
        assert!(!colon_ns.has_scope("mcp2:read"));
        assert!(!colon_ns.has_scope("mcp:"));

        let dot_ns = McpCallerContext::from_token(
            3,
            None,
            "mcp_token:3",
            vec!["mcp.*".to_owned()],
            false,
        );
        assert!(dot_ns.has_scope("mcp.read"));
        assert!(!dot_ns.has_scope("mcp:read"));
        assert!(!dot_ns.has_scope("mcp."));

        let malformed_grants = McpCallerContext::from_token(
            4,
            None,
            "mcp_token:4",
            vec![
                "".to_owned(),
                ":*".to_owned(),
                ".*".to_owned(),
                "mcp::*".to_owned(),
                "mcp: read".to_owned(),
            ],
            false,
        );
        assert!(!malformed_grants.has_scope("mcp:read"));
        assert!(!malformed_grants.has_scope("mcp.read"));
    }

    #[test]
    fn read_only_policy_overrides_broad_token_scopes() {
        let token_caller =
            McpCallerContext::from_token(9, Some(1), "mcp_token:9", vec!["*".to_owned()], false);
        let ro_policy = McpPolicy {
            read_only: true,
            draft_only_policy: false,
        };

        assert!(token_caller.effective_draft_only(&ro_policy));
        assert!(token_caller.require_scope(&ro_policy, McpScope::Read).is_ok());
        assert_eq!(
            token_caller
                .require_scope(&ro_policy, McpScope::Write)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );
        assert_eq!(
            token_caller
                .require_scope(&ro_policy, McpScope::Schema)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );
        assert_eq!(
            token_caller
                .require_scope(&ro_policy, McpScope::Publish)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );
        assert!(!token_caller.can_publish(&ro_policy));
    }

    #[test]
    fn draft_only_policy_blocks_publish_even_when_token_grants_publish_scope() {
        let token_draft_only = McpCallerContext::from_token(
            10,
            Some(2),
            "mcp_token:10",
            vec!["mcp:read".to_owned(), "mcp:write".to_owned(), "mcp:publish".to_owned()],
            true,
        );
        let default_policy = McpPolicy::default();
        assert!(!token_draft_only.can_publish(&default_policy));
        assert_eq!(
            token_draft_only
                .require_scope(&default_policy, McpScope::Publish)
                .unwrap_err()
                .code(),
            DRAFT_POLICY_ENFORCED
        );

        let token_full = McpCallerContext::from_token(
            11,
            Some(2),
            "mcp_token:11",
            vec!["mcp:*".to_owned()],
            false,
        );
        let server_draft_policy = McpPolicy {
            read_only: false,
            draft_only_policy: true,
        };
        assert!(token_full.can_publish(&default_policy));
        assert!(!token_full.can_publish(&server_draft_policy));
        assert_eq!(
            token_full
                .require_scope(&server_draft_policy, McpScope::Publish)
                .unwrap_err()
                .code(),
            DRAFT_POLICY_ENFORCED
        );

        let unauth = McpCallerContext::unauthenticated_http();
        assert_eq!(unauth.transport, McpTransport::StreamableHttp);
        assert!(unauth.scopes.is_empty());
        assert!(unauth.draft_only);
        assert!(!unauth.can_publish(&default_policy));
        assert_eq!(
            unauth
                .require_scope(&default_policy, McpScope::Read)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );
    }

    #[tokio::test]
    async fn noop_sinks_succeed_cleanly() {
        let caller = McpCallerContext::local_stdio(&McpPolicy::default());
        let record = McpAuditRecord::for_caller(&caller, "mcp.tool.get_site_map", "ok");
        assert_eq!(record.actor_type, "mcp_agent");
        assert_eq!(record.actor_id.as_deref(), Some("local_stdio"));
        assert_eq!(record.transport.as_deref(), Some("stdio"));

        let audit_sink = NoopAuditSink;
        assert!(audit_sink.record(record).await.is_ok());

        let review_sink = NoopEditorialReviewSink;
        let receipt = review_sink
            .submit_for_review(EditorialReviewRequest {
                entry_id: "01J00000000000000000000000".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                author_id: Some(1),
                notes: Some("Auto-downgraded by draft policy".to_owned()),
                before_etag: None,
                before_snapshot: None,
            })
            .await
            .expect("noop review sink succeeds");
        assert_eq!(receipt.review_id, None);
        assert_eq!(receipt.status, "in_review");
    }
}
