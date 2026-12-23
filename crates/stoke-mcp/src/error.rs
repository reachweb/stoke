//! Structured, self-healing MCP tool error envelopes (`R3.1` §2.3).
//!
//! Domain, policy, scope, validation, conflict, and template errors are returned as
//! tool-level results (`CallToolResult::error`, `isError: true`) carrying deterministic
//! JSON envelopes so LLM agents can read field-level diagnostics and self-heal on the
//! next turn without opaque JSON-RPC protocol failures.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;

use rmcp::ErrorData;
use rmcp::handler::server::tool::IntoCallToolResult;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use stoke_core::validation::ValidationDiagnostic;

/// Caller lacks the required MCP scope or server is in `--read-only` mode.
pub const UNAUTHORIZED_SCOPE: &str = "UNAUTHORIZED_SCOPE";
/// Requested blueprint, collection, entry, asset, global, navigation, or template was not found.
pub const NOT_FOUND: &str = "NOT_FOUND";
/// Path failed `SafePath` validation (traversal, symlink escape, absolute path, or invalid characters).
pub const PATH_TRAVERSAL_BLOCKED: &str = "PATH_TRAVERSAL_BLOCKED";
/// Entry, global, blueprint, or collection failed Stoke schema / field validation.
pub const BLUEPRINT_VALIDATION_FAILED: &str = "BLUEPRINT_VALIDATION_FAILED";
/// Optimistic concurrency check (`expected_etag`) did not match the current BLAKE3 content hash.
pub const CONFLICT_ETAG_MISMATCH: &str = "CONFLICT_ETAG_MISMATCH";
/// MiniJinja template failed syntax compilation or runtime preview rendering.
pub const TEMPLATE_COMPILE_ERROR: &str = "TEMPLATE_COMPILE_ERROR";
/// Operation would break an active reference / backlink or references a missing target.
pub const BROKEN_REFERENCE: &str = "BROKEN_REFERENCE";
/// Operation violated active `--draft-only` / `draft_only_policy` or missing `mcp:publish` rules.
pub const DRAFT_POLICY_ENFORCED: &str = "DRAFT_POLICY_ENFORCED";
/// Requested AI/semantic search feature is disabled or lacks configured provider credentials.
pub const AI_NOT_CONFIGURED: &str = "AI_NOT_CONFIGURED";
/// Unexpected internal server failure while executing a tool.
pub const INTERNAL_ERROR: &str = "INTERNAL_ERROR";
/// Tool handler has been registered on the MCP router but is not yet implemented.
pub const NOT_IMPLEMENTED: &str = "NOT_IMPLEMENTED";

/// Top-level JSON wire envelope emitted inside `ContentBlock::text(...)` for tool-level errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpErrorEnvelope {
    /// Structured error payload.
    pub error: McpErrorBody,
}

/// Canonical Stoke MCP error body (`R3.1` §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpErrorBody {
    /// Machine-readable uppercase error code constant (e.g., `"BLUEPRINT_VALIDATION_FAILED"`).
    pub code: Cow<'static, str>,
    /// Human- and agent-readable explanation of why the call failed.
    pub message: String,
    /// Optional structured field-level diagnostics for self-healing mutations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<McpErrorDetail>,
    /// Optional MCP resource URI pointing to the relevant Blueprint JSON Schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_resource: Option<String>,
}

impl McpErrorBody {
    /// Constructs a new error body with a static code constant and message.
    #[must_use]
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code: Cow::Borrowed(code),
            message: message.into(),
            details: Vec::new(),
            schema_resource: None,
        }
    }

    /// Attaches structured field-level details to this error body.
    #[must_use]
    pub fn with_details(mut self, details: Vec<McpErrorDetail>) -> Self {
        self.details = details;
        self
    }

    /// Attaches an MCP `schema_resource` URI (e.g. `stoke://blueprints/.../schema.json`).
    #[must_use]
    pub fn with_schema_resource(mut self, uri: impl Into<String>) -> Self {
        self.schema_resource = Some(uri.into());
        self
    }
}

/// Structured field-level diagnostic embedded inside [`McpErrorBody::details`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpErrorDetail {
    /// Canonical dot/bracket field path (or file path for file-level errors).
    pub field_path: String,
    /// Machine-readable validation rule name (e.g., `"required"`, `"url"`, `"enum"`).
    pub rule: String,
    /// Concise description of the expected value or shape.
    pub expected: String,
    /// Sanitized summary of the actual value observed.
    pub actual: String,
    /// Actionable repair instruction for editors and AI agents.
    pub fix_hint: String,
}

impl From<&ValidationDiagnostic> for McpErrorDetail {
    fn from(diag: &ValidationDiagnostic) -> Self {
        Self {
            field_path: diag
                .field_path
                .clone()
                .unwrap_or_else(|| diag.file.clone()),
            rule: diag.rule.clone(),
            expected: diag.expected.clone(),
            actual: diag.actual.clone(),
            fix_hint: diag.fix_hint.clone(),
        }
    }
}

/// Tool-level error converted via [`IntoCallToolResult`] into `CallToolResult::error` (`isError: true`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolError(pub McpErrorBody);

impl McpToolError {
    /// Constructs a tool error with the given static error code and message.
    #[must_use]
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self(McpErrorBody::new(code, message))
    }

    /// Returns the error code string.
    #[must_use]
    pub fn code(&self) -> &str {
        self.0.code.as_ref()
    }

    /// Returns a reference to the wrapped [`McpErrorBody`].
    #[must_use]
    pub const fn body(&self) -> &McpErrorBody {
        &self.0
    }

    /// Consumes this error and returns the wrapped [`McpErrorBody`].
    #[must_use]
    pub fn into_body(self) -> McpErrorBody {
        self.0
    }

    /// Attaches structured field-level details.
    #[must_use]
    pub fn with_details(mut self, details: Vec<McpErrorDetail>) -> Self {
        self.0.details = details;
        self
    }

    /// Attaches a `schema_resource` URI.
    #[must_use]
    pub fn with_schema_resource(mut self, uri: impl Into<String>) -> Self {
        self.0.schema_resource = Some(uri.into());
        self
    }

    /// Creates an [`UNAUTHORIZED_SCOPE`] error.
    #[must_use]
    pub fn unauthorized_scope(message: impl Into<String>) -> Self {
        Self::new(UNAUTHORIZED_SCOPE, message)
    }

    /// Creates a [`NOT_FOUND`] error.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(NOT_FOUND, message)
    }

    /// Creates a [`PATH_TRAVERSAL_BLOCKED`] error.
    #[must_use]
    pub fn path_traversal_blocked(message: impl Into<String>) -> Self {
        Self::new(PATH_TRAVERSAL_BLOCKED, message)
    }

    /// Creates a [`BLUEPRINT_VALIDATION_FAILED`] error with optional details and schema URI.
    #[must_use]
    pub fn blueprint_validation_failed(
        message: impl Into<String>,
        details: Vec<McpErrorDetail>,
        schema_resource: Option<String>,
    ) -> Self {
        let mut body = McpErrorBody::new(BLUEPRINT_VALIDATION_FAILED, message).with_details(details);
        body.schema_resource = schema_resource;
        Self(body)
    }

    /// Creates a [`CONFLICT_ETAG_MISMATCH`] error.
    #[must_use]
    pub fn conflict_etag_mismatch(message: impl Into<String>) -> Self {
        Self::new(CONFLICT_ETAG_MISMATCH, message)
    }

    /// Creates a [`TEMPLATE_COMPILE_ERROR`] error.
    #[must_use]
    pub fn template_compile_error(message: impl Into<String>) -> Self {
        Self::new(TEMPLATE_COMPILE_ERROR, message)
    }

    /// Creates a [`BROKEN_REFERENCE`] error.
    #[must_use]
    pub fn broken_reference(message: impl Into<String>) -> Self {
        Self::new(BROKEN_REFERENCE, message)
    }

    /// Creates a [`DRAFT_POLICY_ENFORCED`] error.
    #[must_use]
    pub fn draft_policy_enforced(message: impl Into<String>) -> Self {
        Self::new(DRAFT_POLICY_ENFORCED, message)
    }

    /// Creates an [`AI_NOT_CONFIGURED`] error when AI/semantic search is disabled or unconfigured.
    #[must_use]
    pub fn ai_not_configured(message: impl Into<String>) -> Self {
        Self::new(AI_NOT_CONFIGURED, message)
    }

    /// Creates an [`INTERNAL_ERROR`] error.
    #[must_use]
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }

    /// Creates a [`NOT_IMPLEMENTED`] error for a registered but unimplemented tool stub.
    #[must_use]
    pub fn not_implemented(tool_name: &str) -> Self {
        Self::new(
            NOT_IMPLEMENTED,
            format!("MCP tool '{tool_name}' is registered but not yet implemented."),
        )
    }

    /// Converts Stoke [`ValidationDiagnostic`]s into a self-healing [`BLUEPRINT_VALIDATION_FAILED`]
    /// error carrying `schema_resource: Some("stoke://blueprints/<blueprint_key>/schema.json")`
    /// when `blueprint_key` is non-empty.
    #[must_use]
    pub fn from_validation_diagnostics(
        blueprint_key: &str,
        diagnostics: &[ValidationDiagnostic],
    ) -> Self {
        let normalized_key = blueprint_key.trim().trim_matches('/');
        let details: Vec<McpErrorDetail> = diagnostics.iter().map(McpErrorDetail::from).collect();
        let display_key = if normalized_key.is_empty() {
            "<unknown>"
        } else {
            normalized_key
        };
        let message = match details.len() {
            0 => format!("Blueprint validation failed for '{display_key}'."),
            // Navigations have no Blueprint, and this limit applies to every file anyway.
            1 if diagnostics[0].rule == "unstorable" => {
                format!("Nothing was saved. {}", diagnostics[0].message)
            }
            1 => format!(
                "Blueprint validation failed for '{display_key}': {}",
                diagnostics[0].message
            ),
            count => {
                format!("Blueprint validation failed for '{display_key}' with {count} errors.")
            }
        };
        let schema_resource = (!normalized_key.is_empty())
            .then(|| format!("stoke://blueprints/{normalized_key}/schema.json"));

        Self::blueprint_validation_failed(message, details, schema_resource)
    }

    /// Serializes this error into its canonical [`McpErrorEnvelope`] JSON string without cloning.
    #[must_use]
    pub fn to_json_envelope(&self) -> String {
        #[derive(Serialize)]
        struct McpErrorEnvelopeRef<'a> {
            error: &'a McpErrorBody,
        }

        serde_json::to_string(&McpErrorEnvelopeRef { error: &self.0 }).unwrap_or_else(|_| {
            r#"{"error":{"code":"INTERNAL_ERROR","message":"failed to serialize tool error"}}"#
                .to_owned()
        })
    }
}

impl fmt::Display for McpToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.0.code, self.0.message)
    }
}

impl Error for McpToolError {}

impl IntoCallToolResult for McpToolError {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        let payload = self.to_json_envelope();
        Ok(CallToolResult::error(vec![ContentBlock::text(payload)]).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolResponse;
    use serde_json::Value;
    use stoke_core::validation::{DiagnosticCategory, DiagnosticSeverity};

    #[test]
    fn error_envelope_omits_empty_details_and_none_schema_resource() {
        let err = McpToolError::not_found("Entry 'hello-stoke' not found");
        let raw = err.to_json_envelope();
        let parsed: Value = serde_json::from_str(&raw).expect("valid json");

        assert_eq!(parsed["error"]["code"], NOT_FOUND);
        assert_eq!(parsed["error"]["message"], "Entry 'hello-stoke' not found");
        assert!(parsed["error"].get("details").is_none());
        assert!(parsed["error"].get("schema_resource").is_none());

        let roundtrip: McpErrorEnvelope = serde_json::from_str(&raw).expect("roundtrip");
        assert_eq!(roundtrip.error.code, NOT_FOUND);
        assert!(roundtrip.error.details.is_empty());
        assert!(roundtrip.error.schema_resource.is_none());
    }

    #[test]
    fn from_validation_diagnostics_populates_details_and_schema_resource() {
        let diagnostics = vec![
            ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Validation,
                file: "content/collections/articles/hello.md".to_owned(),
                field_path: Some("data.blocks[1].cta_url".to_owned()),
                rule: "url".to_owned(),
                expected: "Absolute https:// URL or site-relative /path".to_owned(),
                actual: "not-a-url".to_owned(),
                message: "Field 'data.blocks[1].cta_url' failed rule 'url'.".to_owned(),
                fix_hint: "Prefix with 'https://' or start with '/'.".to_owned(),
            },
            ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: "blueprints/collections/articles/article.yaml".to_owned(),
                field_path: None,
                rule: "schema".to_owned(),
                expected: "Valid blueprint".to_owned(),
                actual: "bad".to_owned(),
                message: "Invalid schema".to_owned(),
                fix_hint: "Fix blueprint YAML".to_owned(),
            },
        ];

        let err = McpToolError::from_validation_diagnostics(
            "collections/articles/article",
            &diagnostics,
        );
        assert_eq!(err.code(), BLUEPRINT_VALIDATION_FAILED);
        assert_eq!(
            err.body().schema_resource.as_deref(),
            Some("stoke://blueprints/collections/articles/article/schema.json")
        );
        assert_eq!(err.body().details.len(), 2);
        assert_eq!(err.body().details[0].field_path, "data.blocks[1].cta_url");
        assert_eq!(err.body().details[0].rule, "url");
        assert_eq!(
            err.body().details[1].field_path,
            "blueprints/collections/articles/article.yaml"
        );

        let raw = err.to_json_envelope();
        let roundtrip: McpErrorEnvelope = serde_json::from_str(&raw).expect("roundtrip");
        assert_eq!(roundtrip.error, *err.body());

        // Trims stray slashes and omits schema_resource when blueprint_key is empty.
        let trimmed = McpToolError::from_validation_diagnostics(
            " /collections/articles/article/ ",
            &diagnostics,
        );
        assert_eq!(
            trimmed.body().schema_resource.as_deref(),
            Some("stoke://blueprints/collections/articles/article/schema.json")
        );
        let empty_key = McpToolError::from_validation_diagnostics(" / ", &diagnostics);
        assert!(empty_key.body().schema_resource.is_none());
    }

    #[test]
    fn into_call_tool_result_sets_is_error_and_emits_parseable_json_text() {
        let err = McpToolError::unauthorized_scope("Missing scope 'mcp:write'.");
        assert_eq!(
            err.to_string(),
            "[UNAUTHORIZED_SCOPE] Missing scope 'mcp:write'."
        );

        let response = err
            .into_call_tool_result()
            .expect("tool error should not become protocol ErrorData");
        let CallToolResponse::Complete(result) = response else {
            panic!("expected CallToolResponse::Complete");
        };

        assert_eq!(result.is_error, Some(true));
        assert!(result.structured_content.is_none());
        assert_eq!(result.content.len(), 1);

        let text = result.content[0]
            .as_text()
            .expect("expected ContentBlock::Text");
        let envelope: McpErrorEnvelope =
            serde_json::from_str(&text.text).expect("valid error JSON envelope");
        assert_eq!(envelope.error.code, UNAUTHORIZED_SCOPE);
        assert_eq!(envelope.error.message, "Missing scope 'mcp:write'.");
    }

    #[test]
    fn constructors_cover_all_standard_error_codes() {
        assert_eq!(
            McpToolError::unauthorized_scope("a").code(),
            UNAUTHORIZED_SCOPE
        );
        assert_eq!(McpToolError::not_found("b").code(), NOT_FOUND);
        assert_eq!(
            McpToolError::path_traversal_blocked("c").code(),
            PATH_TRAVERSAL_BLOCKED
        );
        assert_eq!(
            McpToolError::blueprint_validation_failed("d", vec![], None).code(),
            BLUEPRINT_VALIDATION_FAILED
        );
        assert_eq!(
            McpToolError::conflict_etag_mismatch("e").code(),
            CONFLICT_ETAG_MISMATCH
        );
        assert_eq!(
            McpToolError::template_compile_error("f").code(),
            TEMPLATE_COMPILE_ERROR
        );
        assert_eq!(
            McpToolError::broken_reference("g").code(),
            BROKEN_REFERENCE
        );
        assert_eq!(
            McpToolError::draft_policy_enforced("h").code(),
            DRAFT_POLICY_ENFORCED
        );
        assert_eq!(
            McpToolError::ai_not_configured("ai").code(),
            AI_NOT_CONFIGURED
        );
        assert_eq!(McpToolError::internal_error("i").code(), INTERNAL_ERROR);
        assert_eq!(
            McpToolError::not_implemented("get_site_map").code(),
            NOT_IMPLEMENTED
        );
    }
}
