//! Transport-agnostic MCP authorization policy, caller context, and pure-Rust async sinks.
//!
//! Keeps `stoke-mcp` completely decoupled from web frameworks and SQLx while staying aligned
//! with `src/models/mcp_token.rs`, `src/models/audit_log.rs`, and `src/models/editorial_review.rs`.

use std::collections::{BTreeMap, HashMap};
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
#[error(
    "invalid MCP scope '{0}' (expected one of: mcp:read, mcp:write, mcp:schema, mcp:publish, mcp:submissions)"
)]
pub struct ParseMcpScopeError(pub String);

/// Canonical Stoke MCP authorization scopes (`R3.1` §3, `R11.1` §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum McpScope {
    /// Read-only site, blueprint, content, asset, validation, and preview access.
    #[serde(rename = "mcp:read")]
    Read,
    /// Content mutation access (entries, globals, navigation).
    #[serde(rename = "mcp:write")]
    Write,
    /// Schema and template authoring access (collections, blueprints, forms, scaffolded templates).
    #[serde(rename = "mcp:schema")]
    Schema,
    /// Permission to publish content directly without automatic draft downgrade.
    #[serde(rename = "mcp:publish")]
    Publish,
    /// Opt-in PII scope granting read, triage, and summary access to visitor form submissions.
    ///
    /// Off by default on new PATs and local `stdio` sessions, and NEVER matched by `mcp:*`.
    #[serde(rename = "mcp:submissions")]
    Submissions,
}

impl McpScope {
    /// The four default non-PII Stoke MCP scopes (excludes opt-in `mcp:submissions`).
    pub const ALL_SCOPES: [Self; 4] = [Self::Read, Self::Schema, Self::Write, Self::Publish];

    /// All five canonical Stoke MCP scopes including opt-in `mcp:submissions`.
    pub const ALL_SCOPES_WITH_SUBMISSIONS: [Self; 5] = [
        Self::Read,
        Self::Schema,
        Self::Write,
        Self::Publish,
        Self::Submissions,
    ];

    /// Returns the canonical wire scope string (`"mcp:read"`, `"mcp:submissions"`, etc.).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "mcp:read",
            Self::Write => "mcp:write",
            Self::Schema => "mcp:schema",
            Self::Publish => "mcp:publish",
            Self::Submissions => "mcp:submissions",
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
            "mcp:submissions" => Ok(Self::Submissions),
            other => Err(ParseMcpScopeError(other.to_owned())),
        }
    }
}

/// Server-wide MCP safety policy derived from `config/stoke.yaml` and CLI flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPolicy {
    /// Blocks all mutating scopes regardless of caller grants (`stoke mcp --read-only`).
    pub read_only: bool,
    /// Forces content writes into draft/review workflows (`stoke mcp --draft-only` or config).
    pub draft_only_policy: bool,
    /// Opt-in flag enabling `mcp:submissions` on local `stdio` sessions (`stoke mcp --allow-submissions`
    /// or `mcp.allow_submissions_stdio: true`). Fail-closed `false` by default.
    #[serde(default)]
    pub allow_submissions: bool,
}

impl McpPolicy {
    /// Builds an [`McpPolicy`] from [`McpConfig`] plus optional CLI `--read-only` / `--draft-only` flags.
    #[must_use]
    pub const fn from_config(cfg: &McpConfig, read_only: bool, draft_only_flag: bool) -> Self {
        Self::from_config_with_submissions(cfg, read_only, draft_only_flag, false)
    }

    /// Builds an [`McpPolicy`] from [`McpConfig`] plus CLI `--read-only`, `--draft-only`, and
    /// `--allow-submissions` flags.
    #[must_use]
    pub const fn from_config_with_submissions(
        cfg: &McpConfig,
        read_only: bool,
        draft_only_flag: bool,
        allow_submissions_flag: bool,
    ) -> Self {
        Self {
            read_only,
            draft_only_policy: draft_only_flag || cfg.draft_only_policy,
            allow_submissions: allow_submissions_flag || cfg.allow_submissions_stdio,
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
    /// Constructs the default local `stdio` caller context derived from [`McpPolicy`] (`R3.1` §3, `R11.1` §6.2).
    ///
    /// - `policy.read_only`: `[mcp:read]`, `draft_only: true`
    /// - `policy.draft_only_policy`: `[mcp:read, mcp:schema, mcp:write]`, `draft_only: true`
    /// - default: `[mcp:read, mcp:schema, mcp:write, mcp:publish]`, `draft_only: false`
    /// - `mcp:submissions` is NEVER granted by default; it is appended only when `policy.allow_submissions` is `true`.
    #[must_use]
    pub fn local_stdio(policy: &McpPolicy) -> Self {
        let (mut scopes, draft_only) = if policy.read_only {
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

        if policy.allow_submissions {
            scopes.push(McpScope::Submissions.as_str().to_owned());
        }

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
    /// (`"mcp:*"` or `"mcp.*"`). Opt-in PII scope `mcp:submissions` is NEVER matched by namespace
    /// wildcards (`mcp:*` / `mcp.*`).
    #[must_use]
    pub fn has_scope(&self, scope: &str) -> bool {
        scope_list_grants(self.scopes.iter().map(String::as_str), scope)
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
    /// - Blocks mutating content/schema scopes when `policy.read_only` is `true` ([`UNAUTHORIZED_SCOPE`]).
    ///   (Read-only submission tools may run under `--read-only --allow-submissions`; mutating
    ///   `triage_submission` additionally rejects `policy.read_only` explicitly.)
    /// - Blocks [`McpScope::Publish`] when draft-only policy is active ([`DRAFT_POLICY_ENFORCED`]).
    /// - Blocks any caller lacking `required` ([`UNAUTHORIZED_SCOPE`]).
    pub fn require_scope(
        &self,
        policy: &McpPolicy,
        required: McpScope,
    ) -> Result<(), McpToolError> {
        if policy.read_only && !matches!(required, McpScope::Read | McpScope::Submissions) {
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

/// Shared scope-matching logic used by both [`McpCallerContext::has_scope`] and
/// `src/models/mcp_token.rs::McpToken::has_scope`.
///
/// Supports exact matches (`"mcp:write"`), global wildcard (`"*"`), and namespace wildcards
/// (`"mcp:*"` or `"mcp.*"`). Rejects empty, whitespace-containing, or malformed segments, and
/// strictly prevents `mcp:submissions` (opt-in PII scope) from matching namespace wildcards.
#[must_use]
pub fn scope_list_grants<'a>(
    granted_scopes: impl IntoIterator<Item = &'a str>,
    scope: &str,
) -> bool {
    let requested = scope.trim();
    if !is_valid_scope(requested) {
        return false;
    }

    granted_scopes.into_iter().any(|granted| {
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
            if requested == McpScope::Submissions.as_str() {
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
            if requested == McpScope::Submissions.as_str() {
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
    /// Optional replacement alt text (single string, or per-site text when `site` is set).
    pub alt: Option<String>,
    /// Optional per-site localized alt text map (`{ "el": "...", "en": "..." }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_by_site: Option<indexmap::IndexMap<String, String>>,
    /// Optional site handle scoping `alt` / `clear_alt` to a single language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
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

// =============================================================================
// Form Submissions Operational MCP Sink (`T11.9`, `R11.1 §6.2`)
// =============================================================================

/// Filter and pagination parameters passed to [`FormSubmissionMcpSink::query_submissions`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionQuery {
    pub form_handle: String,
    pub status: Option<String>,
    pub entry_id: Option<String>,
    pub search: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub limit: usize,
    pub offset: usize,
}

/// Per-form submission status counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionCounts {
    pub total: u64,
    pub unread: u64,
    pub read: u64,
    pub replied: u64,
    pub archived: u64,
    pub spam: u64,
    pub last_submitted_at: Option<DateTime<Utc>>,
}

/// Strictly metadata-only file upload summary (never exposes disk paths or file bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionFileMeta {
    pub file_id: String,
    pub field_handle: String,
    pub original_name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub storage_mode: String,
    pub deleted: bool,
    pub created_at: DateTime<Utc>,
}

/// Connect delivery receipt surfaced in MCP `get_submission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionDelivery {
    pub delivery_id: String,
    pub channel: String,
    pub rule_id: String,
    pub rule_name: String,
    pub target_summary: String,
    pub status: String,
    pub attempts: i32,
    pub http_status: Option<i32>,
    pub provider_message_id: Option<String>,
    pub error_message: Option<String>,
    pub dispatched_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Internal editorial note attached to a submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionNote {
    pub id: i64,
    pub user_id: Option<i64>,
    pub author_name: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// Raw submission row returned by [`FormSubmissionMcpSink`] prior to prompt-injection wrapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpSubmissionRecord {
    pub submission_id: String,
    pub form_handle: String,
    pub site: String,
    pub entry_id: Option<String>,
    pub origin_uri: Option<String>,
    pub status: String,
    pub spam_reasons: Vec<String>,
    pub data: serde_json::Map<String, serde_json::Value>,
    pub ip_hash_or_addr: Option<String>,
    pub file_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Paginated submission results returned by [`FormSubmissionMcpSink::query_submissions`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpSubmissionPage {
    pub items: Vec<McpSubmissionRecord>,
    pub total: u64,
    pub limit: usize,
    pub offset: usize,
    pub counts: McpSubmissionCounts,
}

/// Complete detail payload returned by [`FormSubmissionMcpSink::get_submission`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpSubmissionDetail {
    pub submission: McpSubmissionRecord,
    pub user_agent: Option<String>,
    pub connect_dispatched_at: Option<DateTime<Utc>>,
    pub files: Vec<McpSubmissionFileMeta>,
    pub deliveries: Vec<McpSubmissionDelivery>,
    pub notes: Vec<McpSubmissionNote>,
}

/// Triage request DTO passed to [`FormSubmissionMcpSink::triage_submission`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTriageRequest {
    pub form_handle: String,
    pub submission_id: String,
    pub status: Option<String>,
    pub rescue_spam: bool,
    pub dispatch_notifications: bool,
    pub note: Option<String>,
    pub actor_label: String,
    pub user_id: Option<i64>,
}

/// Receipt returned by [`FormSubmissionMcpSink::triage_submission`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTriageReceipt {
    pub submission_id: String,
    pub status: String,
    pub rescued_spam: bool,
    pub connect_deliveries_queued: usize,
    pub note_id: Option<i64>,
}

/// PII-safe aggregate summary returned by [`FormSubmissionMcpSink::summarize_form`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSubmissionSummary {
    pub form_handle: String,
    pub total_non_spam: u64,
    pub by_status: BTreeMap<String, u64>,
    pub by_day: BTreeMap<String, u64>,
    pub by_entry: BTreeMap<String, u64>,
    pub option_distributions: BTreeMap<String, BTreeMap<String, u64>>,
}

/// Structured error returned by [`FormSubmissionMcpSink`] implementations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum McpSubmissionSinkError {
    #[error("submission not found: {0}")]
    NotFound(String),
    #[error("invalid submission request: {0}")]
    InvalidInput(String),
    #[error("submissions database unavailable: {0}")]
    Unavailable(String),
    #[error("submissions database error: {0}")]
    Internal(String),
}

/// Context-free pure-Rust async sink bridging `stoke-mcp` submission tools (`query_submissions`,
/// `get_submission`, `triage_submission`, `summarize_form_submissions`) to the host SQL database.
pub trait FormSubmissionMcpSink: Send + Sync {
    /// Lists paginated submissions matching `query`.
    fn query_submissions<'a>(
        &'a self,
        query: McpSubmissionQuery,
    ) -> BoxFuture<'a, Result<McpSubmissionPage, McpSubmissionSinkError>>;

    /// Fetches a single submission with metadata-only attachments, deliveries, and notes.
    fn get_submission<'a>(
        &'a self,
        form_handle: &'a str,
        submission_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<McpSubmissionDetail>, McpSubmissionSinkError>>;

    /// Performs status transition, spam rescue, and/or note addition on a submission.
    fn triage_submission<'a>(
        &'a self,
        request: McpTriageRequest,
    ) -> BoxFuture<'a, Result<McpTriageReceipt, McpSubmissionSinkError>>;

    /// Returns PII-safe aggregate counts and option histograms for a form.
    fn summarize_form<'a>(
        &'a self,
        form_handle: &'a str,
    ) -> BoxFuture<'a, Result<McpSubmissionSummary, McpSubmissionSinkError>>;

    /// Returns aggregate counts per form handle (for `list_forms` when authorized).
    fn form_counts<'a>(
        &'a self,
        form_handles: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, McpSubmissionCounts>, McpSubmissionSinkError>>;

    /// Deletes all submissions, deliveries, notes, and private upload files for `form_handle`.
    fn delete_all_for_form<'a>(
        &'a self,
        form_handle: &'a str,
    ) -> BoxFuture<'a, Result<u64, McpSubmissionSinkError>>;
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
            allow_submissions: false,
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
            allow_submissions: false,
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

    #[test]
    fn submissions_scope_is_opt_in_and_isolated_from_mcp_wildcard() {
        // 1. ALL_SCOPES stays strictly the 4 non-PII defaults; ALL_SCOPES_WITH_SUBMISSIONS has 5.
        assert_eq!(McpScope::ALL_SCOPES.len(), 4);
        assert!(!McpScope::ALL_SCOPES.contains(&McpScope::Submissions));
        assert_eq!(McpScope::ALL_SCOPES_WITH_SUBMISSIONS.len(), 5);
        assert!(McpScope::ALL_SCOPES_WITH_SUBMISSIONS.contains(&McpScope::Submissions));
        assert_eq!(
            "mcp:submissions".parse::<McpScope>().expect("parse submissions"),
            McpScope::Submissions
        );

        // 2. Default local_stdio omits mcp:submissions unless allow_submissions is explicitly true.
        let default_policy = McpPolicy::default();
        let default_stdio = McpCallerContext::local_stdio(&default_policy);
        assert!(!default_stdio.has_scope("mcp:submissions"));
        assert_eq!(
            default_stdio
                .require_scope(&default_policy, McpScope::Submissions)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );

        let opt_in_policy = McpPolicy {
            read_only: false,
            draft_only_policy: false,
            allow_submissions: true,
        };
        let opt_in_stdio = McpCallerContext::local_stdio(&opt_in_policy);
        assert!(opt_in_stdio.has_scope("mcp:submissions"));
        assert!(
            opt_in_stdio
                .require_scope(&opt_in_policy, McpScope::Submissions)
                .is_ok()
        );

        // 3. `mcp:*` wildcard MUST NOT grant `mcp:submissions`!
        let wildcard_mcp = McpCallerContext::from_token(
            50,
            None,
            "mcp_token:50",
            vec!["mcp:*".to_owned()],
            false,
        );
        assert!(wildcard_mcp.has_scope("mcp:read"));
        assert!(wildcard_mcp.has_scope("mcp:schema"));
        assert!(wildcard_mcp.has_scope("mcp:write"));
        assert!(wildcard_mcp.has_scope("mcp:publish"));
        assert!(
            !wildcard_mcp.has_scope("mcp:submissions"),
            "mcp:* wildcard must NEVER implicitly grant opt-in PII scope mcp:submissions"
        );

        // Explicit `mcp:submissions` grant succeeds.
        let explicit_sub = McpCallerContext::from_token(
            51,
            None,
            "mcp_token:51",
            vec!["mcp:read".to_owned(), "mcp:submissions".to_owned()],
            false,
        );
        assert!(explicit_sub.has_scope("mcp:submissions"));
        assert!(
            explicit_sub
                .require_scope(&default_policy, McpScope::Submissions)
                .is_ok()
        );
    }
}
