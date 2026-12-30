//! Embedded Rust MCP server (`stdio` and Streamable HTTP) exposing Stoke CMS tools & resources.
//!
//! Built on `rmcp v3.15.0` as a standalone pure-Rust crate so local `stoke mcp` CLI
//! invocations and unit tests run without a web framework while Streamable HTTP middleware in the
//! host application injects per-request [`auth::McpCallerContext`] via `http::request::Parts`.

pub mod audit;
pub mod auth;
pub mod error;
pub mod prompts;
pub mod resources;
pub mod server;
pub mod tools;

pub use audit::{
    ChannelEventHook, CompositeAuditSink, McpEventHook, McpInboxEvent, MemoryAuditSink,
    NoopEventHook,
};

pub use auth::{
    AssetMetaReviewReceipt, AssetMetaReviewRequest, AssetMetaReviewSink, BoxFuture,
    EditorialReviewReceipt, EditorialReviewRequest, EditorialReviewSink, FormSubmissionMcpSink,
    McpAuditRecord, McpAuditSink, McpCallerContext, McpPolicy, McpScope, McpSubmissionCounts,
    McpSubmissionDelivery, McpSubmissionDetail, McpSubmissionFileMeta, McpSubmissionNote,
    McpSubmissionPage, McpSubmissionQuery, McpSubmissionRecord, McpSubmissionSinkError,
    McpSubmissionSummary, McpTransport, McpTriageReceipt, McpTriageRequest, NoopAuditSink,
    NoopEditorialReviewSink, ParseMcpScopeError,
};
pub use error::{
    AI_NOT_CONFIGURED, BLUEPRINT_VALIDATION_FAILED, BROKEN_REFERENCE, CONFLICT_ETAG_MISMATCH,
    DRAFT_POLICY_ENFORCED, INTERNAL_ERROR, McpErrorBody, McpErrorDetail, McpErrorEnvelope,
    McpToolError, NOT_FOUND, NOT_IMPLEMENTED, PATH_TRAVERSAL_BLOCKED, TEMPLATE_COMPILE_ERROR,
    UNAUTHORIZED_SCOPE,
};
pub use rmcp::transport::streamable_http_server::session::local::{
    LocalSessionManager, SessionConfig,
};
pub use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
pub use server::StokeMcpServer;

/// Crate version identifier advertised in MCP `ServerConfig` `serverInfo`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
