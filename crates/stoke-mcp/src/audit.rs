//! MCP audit logging & CP AI/MCP Inbox event hook abstractions (`T3.5`).
//!
//! Keeps `crates/stoke-mcp` pure Rust (zero `laravel-rust` dependency) while giving the host
//! application clean seams to:
//! 1. Persist every MCP tool/resource invocation into the operational `audit_logs` SQL table
//!    via [`McpAuditSink`].
//! 2. Emit live [`McpInboxEvent`] notifications for the Control Panel AI/MCP Inbox (e.g., via
//!    Laravel Reverb `McpActionLogged` broadcasts or an in-process broadcast channel) via
//!    [`McpEventHook`] + [`CompositeAuditSink`].

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub use crate::auth::{BoxFuture, McpAuditRecord, McpAuditSink, NoopAuditSink};

/// Real-time event payload emitted for the Control Panel AI/MCP Activity & Approval Inbox
/// whenever an MCP tool or resource call completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpInboxEvent {
    /// Actor category (typically `"mcp_agent"`).
    pub actor_type: String,
    /// Optional actor identifier (e.g. `"local_stdio"` or `"mcp_token:42"`).
    pub actor_id: Option<String>,
    /// Transport used (`"stdio"` or `"streamable_http"`).
    pub transport: Option<String>,
    /// Canonical action name (e.g. `"mcp.tool.upsert_entry"`, `"mcp.resource.read"`).
    pub action: String,
    /// Optional workspace-relative target path or `stoke://` resource URI.
    pub target_path: Option<String>,
    /// Optional human-readable diff or operation summary.
    pub diff_summary: Option<String>,
    /// Optional BLAKE3 content hash prior to mutation.
    pub before_hash: Option<String>,
    /// Optional BLAKE3 content hash after mutation.
    pub after_hash: Option<String>,
    /// Outcome label (`"ok"`, `"denied"`, or `"error"`).
    pub outcome: String,
    /// Execution latency in milliseconds.
    pub duration_ms: Option<i64>,
    /// UTC timestamp when the action completed.
    pub created_at: DateTime<Utc>,
}

impl From<&McpAuditRecord> for McpInboxEvent {
    fn from(record: &McpAuditRecord) -> Self {
        Self {
            actor_type: record.actor_type.clone(),
            actor_id: record.actor_id.clone(),
            transport: record.transport.clone(),
            action: record.action.clone(),
            target_path: record.target_path.clone(),
            diff_summary: record.diff_summary.clone(),
            before_hash: record.before_hash.clone(),
            after_hash: record.after_hash.clone(),
            outcome: record.outcome.clone(),
            duration_ms: record.duration_ms,
            created_at: record.created_at,
        }
    }
}

/// Object-safe pure-Rust async event hook for pushing [`McpInboxEvent`]s to the CP AI/MCP Inbox.
pub trait McpEventHook: Send + Sync {
    /// Emits a single [`McpInboxEvent`].
    fn emit<'a>(&'a self, event: McpInboxEvent) -> BoxFuture<'a, Result<(), String>>;
}

/// Default no-op [`McpEventHook`].
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEventHook;

impl McpEventHook for NoopEventHook {
    fn emit<'a>(&'a self, _event: McpInboxEvent) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Broadcast-channel [`McpEventHook`] for streaming [`McpInboxEvent`]s to subscribers in memory.
#[derive(Debug, Clone)]
pub struct ChannelEventHook {
    tx: broadcast::Sender<McpInboxEvent>,
}

impl ChannelEventHook {
    /// Creates a new [`ChannelEventHook`] with the given channel capacity.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        Self { tx }
    }

    /// Subscribes a receiver to live [`McpInboxEvent`] notifications.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<McpInboxEvent> {
        self.tx.subscribe()
    }
}

impl McpEventHook for ChannelEventHook {
    fn emit<'a>(&'a self, event: McpInboxEvent) -> BoxFuture<'a, Result<(), String>> {
        let _ = self.tx.send(event);
        Box::pin(async { Ok(()) })
    }
}

/// Bounded in-memory [`McpAuditSink`] useful for testing, diagnostics, and embedded inspections.
#[derive(Debug)]
pub struct MemoryAuditSink {
    max_records: usize,
    records: Mutex<Vec<McpAuditRecord>>,
}

impl Default for MemoryAuditSink {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl MemoryAuditSink {
    /// Creates a new [`MemoryAuditSink`] retaining up to `max_records` entries.
    #[must_use]
    pub fn new(max_records: usize) -> Self {
        Self {
            max_records: max_records.max(1),
            records: Mutex::new(Vec::new()),
        }
    }

    /// Returns a cloned snapshot of all recorded [`McpAuditRecord`]s in chronological order.
    #[must_use]
    pub fn records(&self) -> Vec<McpAuditRecord> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Clears all stored records.
    pub fn clear(&self) {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

impl McpAuditSink for MemoryAuditSink {
    fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= self.max_records {
            let overflow = guard.len() + 1 - self.max_records;
            guard.drain(0..overflow);
        }
        guard.push(event);
        Box::pin(async { Ok(()) })
    }
}

/// Composite [`McpAuditSink`] that persists each [`McpAuditRecord`] to a primary sink
/// (e.g. SQL `audit_logs`) and then emits an [`McpInboxEvent`] to an [`McpEventHook`].
#[derive(Clone)]
pub struct CompositeAuditSink {
    primary: Arc<dyn McpAuditSink>,
    event_hook: Arc<dyn McpEventHook>,
}

impl CompositeAuditSink {
    /// Creates a new [`CompositeAuditSink`].
    #[must_use]
    pub fn new(primary: Arc<dyn McpAuditSink>, event_hook: Arc<dyn McpEventHook>) -> Self {
        Self {
            primary,
            event_hook,
        }
    }
}

impl McpAuditSink for CompositeAuditSink {
    fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
        let inbox_event = McpInboxEvent::from(&event);
        Box::pin(async move {
            let primary_res = self.primary.record(event).await;
            if let Err(err) = self.event_hook.emit(inbox_event).await {
                tracing::warn!(
                    target: "stoke::mcp::audit",
                    error = %err,
                    "failed to emit MCP inbox event hook"
                );
            }
            primary_res
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::auth::McpPolicy;
    use crate::tools::test_support::{build_rich_fixture, call_tool_via_mcp};

    #[tokio::test]
    async fn composite_audit_sink_records_tool_writes_and_emits_inbox_events() {
        let fx = build_rich_fixture(McpPolicy::default()).await;
        let memory = Arc::new(MemoryAuditSink::new(64));
        let hook = Arc::new(ChannelEventHook::new(16));
        let mut rx = hook.subscribe();

        let composite = Arc::new(CompositeAuditSink::new(
            Arc::clone(&memory) as Arc<dyn McpAuditSink>,
            Arc::clone(&hook) as Arc<dyn McpEventHook>,
        ));
        let server = fx
            .server
            .clone()
            .with_audit_sink(composite as Arc<dyn McpAuditSink>);

        // 1. Write call succeeds -> emits "ok" record with target_path, after_hash, duration_ms.
        let (is_err, created) = call_tool_via_mcp(
            server.clone(),
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "audited-post",
                "status": "draft",
                "data": { "title": "Audited Post" },
                "commit_message": "Add audited draft"
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {created}");

        let records = memory.records();
        assert_eq!(records.len(), 1);
        let rec = &records[0];
        assert_eq!(rec.actor_type, "mcp_agent");
        assert_eq!(rec.actor_id.as_deref(), Some("local_stdio"));
        assert_eq!(rec.transport.as_deref(), Some("stdio"));
        assert_eq!(rec.action, "mcp.tool.upsert_entry");
        assert_eq!(rec.outcome, "ok");
        assert_eq!(
            rec.target_path.as_deref(),
            Some("content/collections/articles/audited-post.md")
        );
        assert_eq!(rec.diff_summary.as_deref(), Some("Add audited draft"));
        assert!(rec.before_hash.is_none());
        assert_eq!(rec.after_hash.as_deref(), created["etag"].as_str());
        assert!(rec.duration_ms.is_some());

        let event = rx.try_recv().expect("inbox event emitted");
        assert_eq!(event.action, "mcp.tool.upsert_entry");
        assert_eq!(event.outcome, "ok");
        assert_eq!(event.after_hash, rec.after_hash);

        // 2. Denied call under read-only policy -> emits "denied" record + inbox event.
        let ro_fx = build_rich_fixture(McpPolicy {
            read_only: true,
            draft_only_policy: false,
            allow_submissions: false,
        })
        .await;
        let ro_memory = Arc::new(MemoryAuditSink::new(16));
        let ro_hook = Arc::new(ChannelEventHook::new(16));
        let mut ro_rx = ro_hook.subscribe();
        let ro_server = ro_fx.server.clone().with_audit_sink(Arc::new(
            CompositeAuditSink::new(
                Arc::clone(&ro_memory) as Arc<dyn McpAuditSink>,
                Arc::clone(&ro_hook) as Arc<dyn McpEventHook>,
            ),
        ));

        let (is_err, _denied) = call_tool_via_mcp(
            ro_server,
            "delete_entry",
            json!({ "id": "art_draft" }),
        )
        .await;
        assert!(is_err);

        let ro_records = ro_memory.records();
        assert_eq!(ro_records.len(), 1);
        assert_eq!(ro_records[0].action, "mcp.tool.delete_entry");
        assert_eq!(ro_records[0].outcome, "denied");
        let ro_event = ro_rx.try_recv().expect("denied inbox event emitted");
        assert_eq!(ro_event.outcome, "denied");
    }

    #[tokio::test]
    async fn memory_audit_sink_enforces_capacity_ring() {
        let sink = MemoryAuditSink::new(2);
        let caller = crate::auth::McpCallerContext::local_stdio(&McpPolicy::default());
        for idx in 1..=3 {
            sink.record(McpAuditRecord::for_caller(
                &caller,
                format!("mcp.tool.op_{idx}"),
                "ok",
            ))
            .await
            .expect("record");
        }
        let recs = sink.records();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].action, "mcp.tool.op_2");
        assert_eq!(recs[1].action, "mcp.tool.op_3");
        sink.clear();
        assert!(sink.records().is_empty());
    }
}
