//! Real-time MCP audit & editorial review broadcast events for the Control Panel AI/MCP Inbox (`T3.5`, `T5.1`).

use laravel::event::Event;
use stoke_mcp::McpInboxEvent;

/// Broadcast immediately over private Reverb channel `cp.ai.inbox` whenever an MCP tool or
/// resource call completes so the CP AI/MCP Inbox updates live without polling.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.ai.inbox",
    name = "mcp.action.logged",
    immediately,
))]
pub struct McpActionLogged {
    /// Actor category (typically `"mcp_agent"`).
    pub actor_type: String,
    /// Optional actor identifier (`"local_stdio"` or `"mcp_token:<id>"`).
    pub actor_id: Option<String>,
    /// Transport label (`"stdio"` or `"streamable_http"`).
    pub transport: Option<String>,
    /// Canonical action name (`"mcp.tool.upsert_entry"`, `"mcp.resource.read"`, etc.).
    pub action: String,
    /// Optional workspace-relative target path or `stoke://` resource URI.
    pub target_path: Option<String>,
    /// Outcome (`"ok"`, `"denied"`, `"error"`).
    pub outcome: String,
    /// Execution latency in milliseconds.
    pub duration_ms: Option<i64>,
    /// RFC 3339 UTC timestamp.
    pub created_at: String,
}

impl From<McpInboxEvent> for McpActionLogged {
    fn from(event: McpInboxEvent) -> Self {
        Self {
            actor_type: event.actor_type,
            actor_id: event.actor_id,
            transport: event.transport,
            action: event.action,
            target_path: event.target_path,
            outcome: event.outcome,
            duration_ms: event.duration_ms,
            created_at: event.created_at.to_rfc3339(),
        }
    }
}

/// Broadcast immediately over private Reverb channel `cp.ai.inbox` whenever an editorial or
/// AI-authored draft review is submitted, approved, rejected, or cancelled.
#[derive(Debug, Clone, Event)]
#[event(broadcast(
    private = "cp.ai.inbox",
    name = "editorial.review.updated",
    immediately,
))]
pub struct EditorialReviewUpdated {
    /// Primary key of the `editorial_reviews` record.
    #[event(rename = "reviewId")]
    pub review_id: i64,
    /// Target entry ULID.
    #[event(rename = "entryId")]
    pub entry_id: String,
    /// Collection handle containing the reviewed entry.
    pub collection: String,
    /// Site handle containing the reviewed entry.
    pub site: String,
    /// Review lifecycle state (`"in_review"`, `"approved"`, `"rejected"`, `"cancelled"`).
    pub status: String,
    /// Authenticated reviewer user ID once decided, or `None` while pending.
    #[event(rename = "reviewerId")]
    pub reviewer_id: Option<i64>,
    /// RFC 3339 UTC timestamp of the review update.
    #[event(rename = "updatedAt")]
    pub updated_at: String,
}
