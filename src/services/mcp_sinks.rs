//! Host-application SQL audit/review sinks, Reverb inbox event hook, and shared
//! Streamable HTTP MCP runtime (`T3.5`, `T3.6`).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use laravel::model::{create, update};
use stoke_core::search::SearchIndex;
use stoke_mcp::{
    AssetMetaReviewReceipt, AssetMetaReviewRequest, AssetMetaReviewSink, BoxFuture,
    CompositeAuditSink, EditorialReviewReceipt, EditorialReviewRequest, EditorialReviewSink,
    LocalSessionManager, McpAuditRecord, McpAuditSink, McpEventHook, McpInboxEvent, McpPolicy,
    StokeMcpServer, StreamableHttpServerConfig, StreamableHttpService,
};
use tokio::sync::OnceCell;

use crate::compat::workflow::chrono_to_jiff;
use crate::events::{EditorialReviewUpdated, EntrySaved, McpActionLogged};
use crate::http::handlers::cp::entries::{broadcast_entry_saved, entry_display_title};
use crate::http::middleware::mcp_auth::McpAuthState;
use crate::models::{AiProposal, AuditLog, EditorialReview, McpToken, Revision};
use crate::state::AppState;

/// Names what a commit is about: the file's stem, or the folder for `collection.yaml` and
/// `taxonomy.yaml`, which are called the same everywhere.
fn commit_subject(path: &str) -> String {
    let mut parts = path.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    match (stem, parts.next()) {
        ("collection" | "taxonomy", Some(folder)) => folder.to_owned(),
        _ => stem.to_owned(),
    }
}

/// SQL-backed [`McpAuditSink`] persisting every MCP tool and resource invocation into `audit_logs`.
///
/// Stores the booted [`laravel::context::Context`] captured at HTTP server initialization so
/// database writes continue to work inside `rmcp::LocalSessionManager`'s spawned session tasks
/// (which do not inherit Tokio task-locals).
#[derive(Clone)]
pub struct SqlAuditSink {
    ctx: laravel::context::Context,
    connection: Option<String>,
}

impl std::fmt::Debug for SqlAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlAuditSink")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqlAuditSink {
    /// Creates a new [`SqlAuditSink`] bound to `ctx` using the default database connection.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self {
            ctx,
            connection: None,
        }
    }

    /// Scopes all database writes for this sink to a specific named connection registered on
    /// `laravel::db::manager()` (used when `stoke mcp --path <DIR>` targets another workspace).
    #[must_use]
    pub fn with_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }
}

impl McpAuditSink for SqlAuditSink {
    fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
        let ctx = self.ctx.clone();
        let connection = self.connection.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let allow_default_git_autocommit = connection.is_none();
                let run = async move {
                    let created_at = chrono_to_jiff(event.created_at).map_err(|err| {
                        format!("failed to convert audit created_at timestamp: {err}")
                    })?;
                    let action_for_git = event.action.clone();
                    let raw_changed_files: Vec<String> = event
                        .changed_files
                        .iter()
                        .map(|path| path.trim().trim_start_matches('/').replace('\\', "/"))
                        .filter(|path| !path.is_empty())
                        .collect();
                    let target_for_git = event.target_path.clone();
                    let actor_for_git = event.actor_id.clone();

                    let actor_type = event.actor_type;
                    let actor_id = event.actor_id;
                    let transport = event.transport;
                    let action = event.action;
                    let target_path = event.target_path;
                    let diff_summary = event.diff_summary;
                    let before_hash = event.before_hash;
                    let after_hash = event.after_hash;
                    let outcome = event.outcome;
                    let duration_ms = event.duration_ms;

                    laravel::db::transaction(async move |_tx| {
                        create!(AuditLog {
                            actor_type: actor_type,
                            actor_id: actor_id,
                            transport: transport,
                            action: action,
                            target_path: target_path,
                            diff_summary: diff_summary,
                            before_hash: before_hash,
                            after_hash: after_hash,
                            outcome: outcome,
                            duration_ms: duration_ms,
                            created_at: created_at,
                        })
                        .await
                    })
                    .await
                    .map_err(|err| format!("failed to persist audit_logs row: {err}"))?;

                    // Best-effort `git.auto_commit` of every file the call wrote or removed (`T5.6`).
                    // Reads, refusals, and no-op writes report no changed files.
                    // Skipped when scoped to an external `--path` connection so we never commit against
                    // the current working directory's `AppState` / Git repository.
                    if allow_default_git_autocommit
                        && !raw_changed_files.is_empty()
                        && let Ok(state) = laravel::resolve::<AppState>().await
                    {
                        let media_prefix = state.git_service.allowed_media_prefix_async().await;
                        let changed_files: Vec<String> = raw_changed_files
                            .into_iter()
                            .filter(|path| {
                                stoke_git::is_allowlisted_display_path_with_media(
                                    path,
                                    media_prefix.as_deref(),
                                )
                            })
                            .collect();
                        if !changed_files.is_empty() {
                            let actor_label = match actor_for_git.as_deref() {
                                Some("local_stdio") => Some("local-stdio".to_owned()),
                                Some(raw) => {
                                    if let Some(id_str) = raw.strip_prefix("mcp_token:")
                                        && let Ok(tid) = id_str.parse::<i64>()
                                        && let Ok(Some(tok)) = McpToken::find(tid).await
                                    {
                                        Some(tok.name)
                                    } else {
                                        Some(raw.to_owned())
                                    }
                                }
                                None => None,
                            };
                            let subject = commit_subject(
                                target_for_git.as_deref().unwrap_or(&changed_files[0]),
                            );
                            let author = stoke_git::GitAuthor::mcp_agent(actor_label.as_deref());
                            state
                                .auto_commit_if_enabled(
                                    &changed_files,
                                    "mcp",
                                    &action_for_git,
                                    &subject,
                                    &author,
                                )
                                .await;
                        }
                    }
                    Ok(())
                };

                if let Some(conn_name) = connection {
                    laravel::db::manager().using_connection(&conn_name, run).await
                } else {
                    run.await
                }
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

fn collection_handle_from_target_path(target_path: &str) -> Option<&str> {
    let trimmed = target_path.trim().trim_start_matches('/');
    let rest = trimmed.strip_prefix("content/collections/")?;
    let handle = rest.split('/').next()?;
    if handle.is_empty() || handle.contains('.') {
        None
    } else {
        Some(handle)
    }
}

impl McpEventHook for ReverbMcpEventHook {
    fn emit<'a>(&'a self, event: McpInboxEvent) -> BoxFuture<'a, Result<(), String>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let tool_name = event
                    .action
                    .strip_prefix("mcp.tool.")
                    .unwrap_or(event.action.as_str())
                    .to_owned();
                let outcome_ok = event.outcome == "ok";
                let target_path = event.target_path.clone();
                let actor_id = event.actor_id.clone();

                let broadcast_event = McpActionLogged::from(event);
                laravel::event::dispatch(broadcast_event)
                    .await
                    .map_err(|err| format!("failed to dispatch McpActionLogged event: {err}"))?;

                // Keep remote/local sidecar metadata caches fresh after MCP asset metadata edits.
                if outcome_ok
                    && tool_name == "update_asset_meta"
                    && let Ok(state) = laravel::resolve::<AppState>().await
                {
                    state.invalidate_media_metadata_cache(None);
                }

                // Mirror successful MCP entry mutations onto `private-cp.collection.{handle}`
                // so open `Entries/Index` live tables refresh immediately alongside human saves.
                // `delete_term` reports each entry it took the term out of under the entry's path.
                if outcome_ok
                    && matches!(tool_name.as_str(), "upsert_entry" | "delete_entry" | "delete_term")
                    && let Some(ref rel_path) = target_path
                {
                    let normalized = rel_path.trim().trim_start_matches('/').replace('\\', "/");
                    if let Some(handle) = collection_handle_from_target_path(&normalized) {
                        if tool_name != "delete_entry"
                            && let Ok(state) = laravel::resolve::<AppState>().await
                        {
                            let graph = state.content_store.load();
                            if let Some(entry) = graph.entries_by_id.values().find(|e| {
                                e.collection == handle
                                    && e.source_path.to_string_lossy().replace('\\', "/")
                                        == normalized
                            }) {
                                let title = entry_display_title(entry);
                                broadcast_entry_saved(entry, &title).await;
                            }
                        } else if tool_name == "delete_entry" {
                            let deleted_event = EntrySaved {
                                handle: handle.to_owned(),
                                entry_id: String::new(),
                                site: String::new(),
                                slug: String::new(),
                                title: normalized.clone(),
                                status: "deleted".to_owned(),
                                etag: String::new(),
                                updated_by: actor_id.or_else(|| Some("MCP Agent".to_owned())),
                                updated_at: chrono::Utc::now().to_rfc3339(),
                            };
                            if let Err(err) = laravel::broadcast::event(deleted_event).await {
                                tracing::warn!(
                                    target: "stoke::broadcast",
                                    collection = %handle,
                                    error = %err,
                                    "failed to broadcast EntrySaved after MCP delete"
                                );
                            }
                        }
                    }
                }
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
    connection: Option<String>,
}

impl std::fmt::Debug for SqlEditorialReviewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlEditorialReviewSink")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqlEditorialReviewSink {
    /// Creates a new [`SqlEditorialReviewSink`] bound to `ctx` using the default database connection.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self {
            ctx,
            connection: None,
        }
    }

    /// Scopes all database writes for this sink to a specific named connection registered on
    /// `laravel::db::manager()`.
    #[must_use]
    pub fn with_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }
}

impl EditorialReviewSink for SqlEditorialReviewSink {
    fn submit_for_review<'a>(
        &'a self,
        request: EditorialReviewRequest,
    ) -> BoxFuture<'a, Result<EditorialReviewReceipt, String>> {
        let ctx = self.ctx.clone();
        let connection = self.connection.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let run = async move {
                    let row = laravel::db::transaction(async move |_tx| {
                        // Reuse any already-open `in_review` review for `(entry_id, site)` so
                        // repeated policy-downgraded MCP writes update `notes` and `updated_at`
                        // in place while preserving the original pre-AI `base_etag` and
                        // `base_revision_id` (matching `cms_bridge/write.rs`).
                        let existing_open = EditorialReview::query()
                            .filter(EditorialReview::entry_id.eq(request.entry_id.as_str()))
                            .filter(EditorialReview::site.eq(request.site.as_str()))
                            .filter(EditorialReview::status.eq("in_review"))
                            .order_by(EditorialReview::id.desc())
                            .first()
                            .await?;

                        if let Some(mut open_review) = existing_open {
                            let next_notes = request.notes.or_else(|| open_review.notes.clone());
                            update!(open_review {
                                notes: next_notes,
                                updated_at: laravel::now().timestamp(),
                            })
                            .await?;
                            return Ok::<_, laravel::Error>(open_review);
                        }

                        let mut base_revision_id: Option<i64> = None;
                        let base_etag = request.before_etag.clone();

                        if let Some(ref yaml_snapshot) = request.before_snapshot {
                            let snap_hash =
                                blake3::hash(yaml_snapshot.as_bytes()).to_hex().to_string();
                            let existing_rev = Revision::query()
                                .filter(Revision::entry_id.eq(&request.entry_id))
                                .filter(Revision::collection.eq(&request.collection))
                                .filter(Revision::site.eq(&request.site))
                                .filter(Revision::content_hash.eq(&snap_hash))
                                .first()
                                .await?;

                            if let Some(rev) = existing_rev {
                                base_revision_id = Some(rev.id);
                            } else {
                                let rev = create!(Revision {
                                    entry_id: request.entry_id.clone(),
                                    collection: request.collection.clone(),
                                    site: request.site.clone(),
                                    content_hash: snap_hash,
                                    yaml_snapshot: yaml_snapshot.clone(),
                                    author_id: None,
                                    message: Some("Baseline snapshot before MCP draft".to_owned()),
                                })
                                .await?;
                                base_revision_id = Some(rev.id);
                            }
                        }

                        create!(EditorialReview {
                            entry_id: request.entry_id,
                            collection: request.collection,
                            site: request.site,
                            status: "in_review",
                            author_id: request.author_id,
                            notes: request.notes,
                            base_etag: base_etag,
                            base_revision_id: base_revision_id,
                        })
                        .await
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
                };

                if let Some(conn_name) = connection {
                    laravel::db::manager().using_connection(&conn_name, run).await
                } else {
                    run.await
                }
            })
            .await
        })
    }
}

/// SQL-backed [`AssetMetaReviewSink`] staging draft-only MCP `update_asset_meta` mutations
/// into `ai_proposals` (`kind = "alt_text"`) for human approval in `/cp/ai-inbox` (`T10.1`).
#[derive(Clone)]
pub struct SqlAssetMetaReviewSink {
    ctx: laravel::context::Context,
    connection: Option<String>,
}

impl std::fmt::Debug for SqlAssetMetaReviewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlAssetMetaReviewSink")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl SqlAssetMetaReviewSink {
    /// Creates a new [`SqlAssetMetaReviewSink`] bound to `ctx` using the default database connection.
    #[must_use]
    pub const fn new(ctx: laravel::context::Context) -> Self {
        Self {
            ctx,
            connection: None,
        }
    }

    /// Scopes all database writes for this sink to a specific named connection registered on
    /// `laravel::db::manager()` (used when `stoke mcp --path <DIR>` targets another workspace).
    #[must_use]
    pub fn with_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }
}

impl AssetMetaReviewSink for SqlAssetMetaReviewSink {
    fn stage_asset_meta<'a>(
        &'a self,
        request: AssetMetaReviewRequest,
    ) -> BoxFuture<'a, Result<AssetMetaReviewReceipt, String>> {
        let ctx = self.ctx.clone();
        let connection = self.connection.clone();
        Box::pin(async move {
            ctx.scope(async move {
                let run = async move {
                    let now_ts = chrono_to_jiff(chrono::Utc::now())
                        .unwrap_or_else(|_| laravel::now().timestamp());
                    let target_key = request.path.clone();
                    let path_for_event = request.path.clone();
                    let actor_type_for_event = request.actor_type.clone();
                    let actor_id_for_event = request.actor_id.clone();

                    let payload_val = serde_json::json!({
                        "source": "mcp",
                        "actorId": request.actor_id,
                        "alt": request.alt,
                        "caption": request.caption,
                        "credit": request.credit,
                        "focalPoint": request.focal_point,
                        "clearAlt": request.clear_alt,
                        "clearCaption": request.clear_caption,
                        "clearCredit": request.clear_credit,
                        "expectedEtag": request.expected_etag,
                        "notes": request.notes,
                    });
                    let payload_str = serde_json::to_string(&payload_val).map_err(|err| {
                        format!("failed to serialize asset metadata proposal payload: {err}")
                    })?;
                    let requested_by_user_id = request.user_id;

                    let row = laravel::db::transaction(async move |_tx| {
                        laravel::db::table("ai_proposals")
                            .filter(laravel::db::col("kind").eq("alt_text"))
                            .filter(laravel::db::col("status").eq("pending"))
                            .filter(laravel::db::col("target_key").eq(target_key.as_str()))
                            .update(laravel::db::values! {
                                status: "rejected",
                                decided_at: now_ts,
                                updated_at: now_ts,
                            })
                            .await?;

                        create!(AiProposal {
                            kind: "alt_text",
                            status: "pending",
                            target_key: target_key,
                            collection: None::<String>,
                            site: None::<String>,
                            payload_json: payload_str,
                            requested_by_user_id: requested_by_user_id,
                            decided_by_user_id: None::<i64>,
                            decided_at: None::<laravel::time::Timestamp>,
                        })
                        .await
                    })
                    .await
                    .map_err(|err| format!("failed to persist ai_proposals row: {err}"))?;

                    let event = McpActionLogged {
                        actor_type: actor_type_for_event,
                        actor_id: Some(actor_id_for_event),
                        transport: None,
                        action: "mcp.tool.update_asset_meta".to_owned(),
                        target_path: Some(path_for_event),
                        outcome: "awaiting_approval".to_owned(),
                        duration_ms: None,
                        created_at: chrono::Utc::now().to_rfc3339(),
                    };
                    if let Err(err) = laravel::event::dispatch(event).await {
                        tracing::warn!(
                            target: "stoke::broadcast",
                            proposal_id = row.id,
                            error = %err,
                            "failed to broadcast McpActionLogged event for staged asset metadata proposal (continuing)"
                        );
                    }

                    Ok(AssetMetaReviewReceipt {
                        proposal_id: Some(row.id),
                        status: row.status,
                    })
                };

                if let Some(conn_name) = connection {
                    laravel::db::manager().using_connection(&conn_name, run).await
                } else {
                    run.await
                }
            })
            .await
        })
    }
}

/// Builds a Streamable HTTP [`StokeMcpServer`] optionally linked to a live atomic
/// `draft_only_policy` flag from [`McpAuthState`].
pub async fn build_http_mcp_server_with_policy_flag(
    state: &AppState,
    draft_only_flag: Option<Arc<AtomicBool>>,
) -> Result<StokeMcpServer, String> {
    let ctx = laravel::context::Context::current()
        .ok_or_else(|| "cannot initialize HTTP MCP server outside laravel::context::Context".to_owned())?;

    // Ensure non-local storage adapters (e.g. S3) retain a fallback Context when invoked from
    // `rmcp::LocalSessionManager` tasks spawned via `tokio::spawn`.
    state.attach_storage_context(ctx.clone());

    // Reuse the shared auto-synced FTS5 index from `AppState` instead of spawning a duplicate
    // in-memory SQLite index and sync listener on first `/mcp` request.
    let fts = state
        .search_index()
        .await
        .map_err(|err| format!("failed to initialize MCP FTS5 search index: {err}"))?;

    let search_index: Arc<dyn SearchIndex> = fts;
    let live_cfg = state.content_store.config();
    let policy = McpPolicy::from_config(&live_cfg.mcp, false, false);
    let audit_sink: Arc<dyn McpAuditSink> = Arc::new(CompositeAuditSink::new(
        Arc::new(SqlAuditSink::new(ctx.clone())),
        Arc::new(ReverbMcpEventHook::new(ctx.clone())),
    ));
    let review_sink: Arc<dyn EditorialReviewSink> = Arc::new(SqlEditorialReviewSink::new(ctx.clone()));
    let asset_meta_review_sink: Arc<dyn AssetMetaReviewSink> =
        Arc::new(SqlAssetMetaReviewSink::new(ctx.clone()));
    let semantic_search = state.semantic_search_with_context(ctx);

    let mut server = StokeMcpServer::new(
        Arc::clone(&state.content_store),
        Arc::clone(&state.templates),
        Arc::clone(&state.media_service),
        search_index,
        policy,
    )
    .with_semantic_search(semantic_search)
    .with_audit_sink(audit_sink)
    .with_review_sink(review_sink)
    .with_asset_meta_review_sink(asset_meta_review_sink);

    if let Some(flag) = draft_only_flag {
        server = server.with_dynamic_draft_policy(flag);
    }

    Ok(server)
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
                let server = build_http_mcp_server_with_policy_flag(
                    app_state,
                    Some(auth_state.draft_only_flag()),
                )
                .await?;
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
