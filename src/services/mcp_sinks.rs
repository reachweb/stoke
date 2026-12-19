//! Host-application SQL audit/review sinks, Reverb inbox event hook, and shared
//! Streamable HTTP MCP runtime (`T3.5`, `T3.6`).

use std::sync::Arc;
use std::time::Duration;

use laravel::model::create;
use stoke_core::search::{SearchIndex, SqliteFts5Search};
use stoke_mcp::{
    BoxFuture, CompositeAuditSink, EditorialReviewReceipt, EditorialReviewRequest,
    EditorialReviewSink, LocalSessionManager, McpAuditRecord, McpAuditSink, McpEventHook,
    McpInboxEvent, McpPolicy, StokeMcpServer, StreamableHttpServerConfig, StreamableHttpService,
};
use tokio::sync::OnceCell;

use crate::compat::workflow::chrono_to_jiff;
use crate::events::{EditorialReviewUpdated, McpActionLogged};
use crate::http::middleware::mcp_auth::McpAuthState;
use crate::models::{AuditLog, EditorialReview};
use crate::state::AppState;

/// SQL-backed [`McpAuditSink`] persisting every MCP tool and resource invocation into `audit_logs`.
///
/// Stores the booted [`laravel::context::Context`] captured at HTTP server initialization so
/// database writes continue to work inside `rmcp::LocalSessionManager`'s spawned session tasks
/// (which do not inherit Tokio task-locals).
#[derive(Clone)]
pub struct SqlAuditSink {
    ctx: laravel::context::Context,
}

impl std::fmt::Debug for SqlAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlAuditSink").finish_non_exhaustive()
    }
}

impl SqlAuditSink {
    /// Creates a new [`SqlAuditSink`] bound to `ctx`.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self { ctx }
    }
}

impl McpAuditSink for SqlAuditSink {
    fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let created_at = chrono_to_jiff(event.created_at)
                    .map_err(|err| format!("failed to convert audit created_at timestamp: {err}"))?;
                create!(AuditLog {
                    actor_type: event.actor_type,
                    actor_id: event.actor_id,
                    transport: event.transport,
                    action: event.action,
                    target_path: event.target_path,
                    diff_summary: event.diff_summary,
                    before_hash: event.before_hash,
                    after_hash: event.after_hash,
                    outcome: event.outcome,
                    duration_ms: event.duration_ms,
                    created_at: created_at,
                })
                .await
                .map_err(|err| format!("failed to persist audit_logs row: {err}"))?;
                Ok(())
            })
            .await
        })
    }
}

/// Laravel Reverb [`McpEventHook`] broadcasting [`McpActionLogged`] immediately to `cp.ai.inbox`.
#[derive(Clone)]
pub struct ReverbMcpEventHook {
    ctx: laravel::context::Context,
}

impl std::fmt::Debug for ReverbMcpEventHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReverbMcpEventHook").finish_non_exhaustive()
    }
}

impl ReverbMcpEventHook {
    /// Creates a new [`ReverbMcpEventHook`] bound to `ctx`.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self { ctx }
    }
}

impl McpEventHook for ReverbMcpEventHook {
    fn emit<'a>(&'a self, event: McpInboxEvent) -> BoxFuture<'a, Result<(), String>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let broadcast_event = McpActionLogged::from(event);
                laravel::event::dispatch(broadcast_event)
                    .await
                    .map_err(|err| format!("failed to dispatch McpActionLogged event: {err}"))?;
                Ok(())
            })
            .await
        })
    }
}

/// SQL-backed [`EditorialReviewSink`] persisting draft-downgraded MCP entries into `editorial_reviews`.
#[derive(Clone)]
pub struct SqlEditorialReviewSink {
    ctx: laravel::context::Context,
}

impl std::fmt::Debug for SqlEditorialReviewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlEditorialReviewSink")
            .finish_non_exhaustive()
    }
}

impl SqlEditorialReviewSink {
    /// Creates a new [`SqlEditorialReviewSink`] bound to `ctx`.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self { ctx }
    }
}

impl EditorialReviewSink for SqlEditorialReviewSink {
    fn submit_for_review<'a>(
        &'a self,
        request: EditorialReviewRequest,
    ) -> BoxFuture<'a, Result<EditorialReviewReceipt, String>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let row = create!(EditorialReview {
                    entry_id: request.entry_id,
                    collection: request.collection,
                    site: request.site,
                    status: "in_review",
                    author_id: request.author_id,
                    notes: request.notes,
                })
                .await
                .map_err(|err| format!("failed to persist editorial_reviews row: {err}"))?;

                let updated_at = crate::compat::workflow::jiff_to_chrono(row.updated_at)
                    .unwrap_or_else(|_| chrono::Utc::now())
                    .to_rfc3339();
                let review_event = EditorialReviewUpdated {
                    review_id: row.id,
                    entry_id: row.entry_id.clone(),
                    collection: row.collection.clone(),
                    site: row.site.clone(),
                    status: row.status.clone(),
                    reviewer_id: row.reviewer_id,
                    updated_at,
                };
                if let Err(err) = laravel::event::dispatch(review_event).await {
                    tracing::warn!(
                        target: "stoke::broadcast",
                        review_id = row.id,
                        error = %err,
                        "failed to broadcast EditorialReviewUpdated event (continuing)"
                    );
                }

                Ok(EditorialReviewReceipt {
                    review_id: Some(row.id),
                    status: row.status,
                })
            })
            .await
        })
    }
}

/// Builds a Streamable HTTP [`StokeMcpServer`] wired to [`SqlAuditSink`], [`ReverbMcpEventHook`],
/// [`SqlEditorialReviewSink`], and an auto-synced in-memory [`SqliteFts5Search`] index.
pub async fn build_http_mcp_server(state: &AppState) -> Result<StokeMcpServer, String> {
    let ctx = laravel::context::Context::current()
        .ok_or_else(|| "cannot initialize HTTP MCP server outside laravel::context::Context".to_owned())?;

    let fts = Arc::new(
        SqliteFts5Search::in_memory()
            .await
            .map_err(|err| format!("failed to initialize MCP FTS5 search index: {err}"))?,
    );
    let _sync_task = Arc::clone(&fts).spawn_sync_listener(Arc::clone(&state.content_store));
    let graph = state.content_store.load();
    fts.rebuild_all(&graph)
        .await
        .map_err(|err| format!("failed to hydrate MCP FTS5 search index: {err}"))?;

    let search_index: Arc<dyn SearchIndex> = fts;
    let policy = McpPolicy::from_config(&state.config.mcp, false, false);
    let audit_sink: Arc<dyn McpAuditSink> = Arc::new(CompositeAuditSink::new(
        Arc::new(SqlAuditSink::new(ctx.clone())),
        Arc::new(ReverbMcpEventHook::new(ctx.clone())),
    ));
    let review_sink: Arc<dyn EditorialReviewSink> = Arc::new(SqlEditorialReviewSink::new(ctx));

    Ok(StokeMcpServer::new(
        Arc::clone(&state.content_store),
        Arc::clone(&state.templates),
        Arc::clone(&state.media_service),
        search_index,
        policy,
    )
    .with_audit_sink(audit_sink)
    .with_review_sink(review_sink))
}

/// Container-registered singleton holding [`McpAuthState`] and the lazily initialized
/// [`StreamableHttpService`] + [`LocalSessionManager`] shared across all `/mcp` HTTP requests.
#[derive(Clone)]
pub struct McpHttpRuntime {
    auth_state: Arc<McpAuthState>,
    service_cell: Arc<OnceCell<StreamableHttpService<StokeMcpServer, LocalSessionManager>>>,
}

impl McpHttpRuntime {
    /// Creates a new [`McpHttpRuntime`] backed by `auth_state`.
    #[must_use]
    pub fn new(auth_state: Arc<McpAuthState>) -> Self {
        Self {
            auth_state,
            service_cell: Arc::new(OnceCell::new()),
        }
    }

    /// Returns the shared fail-closed [`McpAuthState`].
    #[must_use]
    pub const fn auth_state(&self) -> &Arc<McpAuthState> {
        &self.auth_state
    }

    /// Returns the shared [`StreamableHttpService`], initializing it once on first request.
    pub async fn get_or_init_service(
        &self,
        app_state: &AppState,
    ) -> Result<StreamableHttpService<StokeMcpServer, LocalSessionManager>, String> {
        let auth_state = Arc::clone(&self.auth_state);
        let svc = self
            .service_cell
            .get_or_try_init(|| async move {
                let server = build_http_mcp_server(app_state).await?;
                let http_cfg = StreamableHttpServerConfig::default()
                    .with_sse_keep_alive(Some(Duration::from_secs(15)))
                    .with_sse_retry(Some(Duration::from_secs(3)))
                    .with_allowed_origins(auth_state.allowed_origins().to_vec())
                    .enforce_origin_validation()
                    .with_allowed_hosts(auth_state.allowed_hosts().to_vec());
                Ok::<_, String>(server.into_streamable_http_service(http_cfg))
            })
            .await?;
        Ok(svc.clone())
    }
}
