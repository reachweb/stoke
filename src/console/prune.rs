//! `stoke maintenance:prune` isolated scheduled console command (`R7.1` Wave 4).
//!
//! Prunes expired `draft_autosaves`, historical `webhook_deliveries`, and aged `audit_logs`
//! using keyset-paginated `Model::query()...chunk_by_id(chunk_size)` streams so large tables
//! are cleaned with bounded memory and zero OFFSET-skip anomalies.

use laravel::config::Env;
use laravel::console::{Console, clap};
use laravel::db;
use laravel::stream::TryStreamExt;
use laravel::time::{Dates as _, Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::models::{AuditLog, DraftAutosave, GitSyncRun, WebhookDelivery};
use crate::services::form_submissions::{FormPruneSummary, FormSubmissionService};
use crate::state::AppState;

/// Environment variable configuring `draft_autosaves` retention in days (`0` disables).
pub const ENV_PRUNE_AUTOSAVES_DAYS: &str = "STOKE_PRUNE_AUTOSAVES_DAYS";

/// Environment variable configuring `webhook_deliveries` retention in days (`0` disables).
pub const ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS: &str = "STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS";

/// Environment variable configuring `audit_logs` retention in days (`0` disables).
pub const ENV_PRUNE_AUDIT_LOGS_DAYS: &str = "STOKE_PRUNE_AUDIT_LOGS_DAYS";

/// Environment variable configuring `agent_conversations` retention in days (`0` disables).
pub const ENV_PRUNE_AI_CONVERSATIONS_DAYS: &str = "STOKE_PRUNE_AI_CONVERSATIONS_DAYS";

/// Environment variable configuring `git_sync_runs` retention in days (`0` disables).
pub const ENV_PRUNE_GIT_SYNCS_DAYS: &str = "STOKE_PRUNE_GIT_SYNCS_DAYS";

/// Default retention window (days) for provisional `draft_autosaves`.
pub const DEFAULT_PRUNE_AUTOSAVES_DAYS: u64 = 30;

/// Default retention window (days) for historical `webhook_deliveries`.
pub const DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS: u64 = 30;

/// Default retention window (days) for `audit_logs` (`0` disables pruning).
pub const DEFAULT_PRUNE_AUDIT_LOGS_DAYS: u64 = 90;

/// Default retention window (days) for AI `agent_conversations` (`0` disables pruning).
pub const DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS: u64 = 30;

/// Default retention window (days) for historical `git_sync_runs` (`0` disables pruning).
pub const DEFAULT_PRUNE_GIT_SYNCS_DAYS: u64 = 30;

/// Default keyset batch size passed to `chunk_by_id`.
pub const DEFAULT_PRUNE_CHUNK_SIZE: u64 = 200;

const MAX_PRUNE_CHUNK_SIZE: u64 = 5_000;

const PRUNE_ISOLATION_LOCK_KEY: &str = "framework/command:17:maintenance:prune";

/// Retention configuration resolved from `laravel::config::Env` (`.env`, process env, and test
/// `.with_env(...)` overrides) during `StokeCoreProvider::config`.
///
/// Storing per-field parse results ensures unrelated commands never fail on a typo while
/// `maintenance:prune` fails closed instead of silently falling back to destructive defaults.
#[derive(Debug, Clone)]
pub struct PruneRetentionConfig {
    /// Parsed `STOKE_PRUNE_AUTOSAVES_DAYS` or validation error.
    pub autosaves_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS` or validation error.
    pub webhook_deliveries_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_AUDIT_LOGS_DAYS` or validation error.
    pub audit_logs_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_AI_CONVERSATIONS_DAYS` or validation error.
    pub ai_conversations_days: Result<u64, String>,
    /// Parsed `STOKE_PRUNE_GIT_SYNCS_DAYS` or validation error.
    pub git_syncs_days: Result<u64, String>,
}

impl Default for PruneRetentionConfig {
    fn default() -> Self {
        Self {
            autosaves_days: Ok(DEFAULT_PRUNE_AUTOSAVES_DAYS),
            webhook_deliveries_days: Ok(DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS),
            audit_logs_days: Ok(DEFAULT_PRUNE_AUDIT_LOGS_DAYS),
            ai_conversations_days: Ok(DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS),
            git_syncs_days: Ok(DEFAULT_PRUNE_GIT_SYNCS_DAYS),
        }
    }
}

impl PruneRetentionConfig {
    /// Resolves retention windows from Laravel's active [`Env`] (honoring `.env` and test overrides).
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            autosaves_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AUTOSAVES_DAYS).as_deref(),
                ENV_PRUNE_AUTOSAVES_DAYS,
                DEFAULT_PRUNE_AUTOSAVES_DAYS,
            ),
            webhook_deliveries_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS)
                    .as_deref(),
                ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS,
                DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS,
            ),
            audit_logs_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AUDIT_LOGS_DAYS).as_deref(),
                ENV_PRUNE_AUDIT_LOGS_DAYS,
                DEFAULT_PRUNE_AUDIT_LOGS_DAYS,
            ),
            ai_conversations_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_AI_CONVERSATIONS_DAYS)
                    .as_deref(),
                ENV_PRUNE_AI_CONVERSATIONS_DAYS,
                DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS,
            ),
            git_syncs_days: parse_retention_env_value(
                env.get::<String>(ENV_PRUNE_GIT_SYNCS_DAYS).as_deref(),
                ENV_PRUNE_GIT_SYNCS_DAYS,
                DEFAULT_PRUNE_GIT_SYNCS_DAYS,
            ),
        }
    }

    fn from_process_env() -> Self {
        Self {
            autosaves_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AUTOSAVES_DAYS).ok().as_deref(),
                ENV_PRUNE_AUTOSAVES_DAYS,
                DEFAULT_PRUNE_AUTOSAVES_DAYS,
            ),
            webhook_deliveries_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS)
                    .ok()
                    .as_deref(),
                ENV_PRUNE_WEBHOOK_DELIVERIES_DAYS,
                DEFAULT_PRUNE_WEBHOOK_DELIVERIES_DAYS,
            ),
            audit_logs_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AUDIT_LOGS_DAYS).ok().as_deref(),
                ENV_PRUNE_AUDIT_LOGS_DAYS,
                DEFAULT_PRUNE_AUDIT_LOGS_DAYS,
            ),
            ai_conversations_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_AI_CONVERSATIONS_DAYS)
                    .ok()
                    .as_deref(),
                ENV_PRUNE_AI_CONVERSATIONS_DAYS,
                DEFAULT_PRUNE_AI_CONVERSATIONS_DAYS,
            ),
            git_syncs_days: parse_retention_env_value(
                std::env::var(ENV_PRUNE_GIT_SYNCS_DAYS).ok().as_deref(),
                ENV_PRUNE_GIT_SYNCS_DAYS,
                DEFAULT_PRUNE_GIT_SYNCS_DAYS,
            ),
        }
    }
}

/// Per-table pruning summary returned inside [`MaintenancePruneReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneTableSummary {
    /// Retention window in days (`0` means pruning was disabled for this table).
    pub retention_days: u64,
    /// Number of rows deleted (or eligible when `dry_run = true`).
    pub rows: u64,
    /// Number of `chunk_by_id` pages scanned.
    pub chunks: u64,
    /// `false` if the table did not exist in the operational schema.
    pub table_present: bool,
}

/// Structured output emitted by `stoke maintenance:prune --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenancePruneReport {
    /// `true` when pruning completed without errors.
    pub ok: bool,
    /// Optional top-level error message when pruning could not run (e.g., invalid options or lock contention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether this run was a non-destructive `--dry-run`.
    pub dry_run: bool,
    /// Chunk size used for `chunk_by_id` pagination.
    pub chunk_size: u64,
    /// Pruning summary for `draft_autosaves`.
    pub draft_autosaves: PruneTableSummary,
    /// Pruning summary for `webhook_deliveries`.
    pub webhook_deliveries: PruneTableSummary,
    /// Pruning summary for `audit_logs`.
    pub audit_logs: PruneTableSummary,
    /// Pruning summary for AI `agent_conversations` (chunked, transactional, TOCTOU-safe).
    #[serde(default)]
    pub ai_conversations: PruneTableSummary,
    /// Pruning summary for historical `git_sync_runs`.
    #[serde(default)]
    pub git_sync_runs: PruneTableSummary,
    /// Pruning summary for form submissions, spam quarantine, and ephemeral upload files.
    #[serde(default)]
    pub form_submissions: FormPruneSummary,
}

/// Isolated CLI command pruning aged operational database records via `chunk_by_id`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "maintenance:prune",
    alias = "stoke:maintenance:prune",
    about = "Prune expired draft autosaves, old webhook deliveries, aged audit logs, stale AI conversations, and historical Git sync runs"
)]
pub struct MaintenancePruneCommand {
    /// Retention in days for `draft_autosaves` (`0` disables; defaults to STOKE_PRUNE_AUTOSAVES_DAYS or 30).
    #[arg(long)]
    pub autosaves_days: Option<u64>,

    /// Retention in days for `webhook_deliveries` (`0` disables; defaults to STOKE_PRUNE_WEBHOOK_DELIVERIES_DAYS or 30).
    #[arg(long)]
    pub webhooks_days: Option<u64>,

    /// Retention in days for `audit_logs` (`0` disables; defaults to STOKE_PRUNE_AUDIT_LOGS_DAYS or 90).
    #[arg(long)]
    pub audit_days: Option<u64>,

    /// Retention in days for AI `agent_conversations` (`0` disables; defaults to STOKE_PRUNE_AI_CONVERSATIONS_DAYS or 30).
    #[arg(long)]
    pub ai_conversations_days: Option<u64>,

    /// Retention in days for `git_sync_runs` (`0` disables; defaults to STOKE_PRUNE_GIT_SYNCS_DAYS or 30).
    #[arg(long)]
    pub git_syncs_days: Option<u64>,

    /// Keyset batch size for `chunk_by_id` (`1..=5000`, default 200).
    #[arg(long, default_value_t = DEFAULT_PRUNE_CHUNK_SIZE)]
    pub chunk_size: u64,

    /// Count eligible rows via `chunk_by_id` without deleting any records.
    #[arg(long)]
    pub dry_run: bool,

    /// Emit structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl MaintenancePruneCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let dry_run = self.dry_run;
        let chunk_size = self.chunk_size;
        let lock = match laravel::cache::lock(PRUNE_ISOLATION_LOCK_KEY, 30.minutes()) {
            Ok(lock) => lock,
            Err(err) => {
                return emit_prune_error(
                    console,
                    as_json,
                    dry_run,
                    chunk_size,
                    &format!("Failed to initialize maintenance:prune lock: {err}"),
                );
            }
        };
        let lock_res = match lock.get(|| execute_prune(self, console)).await {
            Ok(res) => res,
            Err(err) => {
                return emit_prune_error(
                    console,
                    as_json,
                    dry_run,
                    chunk_size,
                    &format!("Failed while running maintenance:prune: {err}"),
                );
            }
        };
        if let Some(code) = lock_res {
            return Ok(code);
        }

        let msg = "The [maintenance:prune] command is already running.";
        if as_json {
            emit_prune_error(console, true, dry_run, chunk_size, msg)
        } else {
            console.line(msg);
            Ok(1)
        }
    }
}

async fn execute_prune(cmd: MaintenancePruneCommand, console: &mut Console) -> laravel::Result<u8> {
    if cmd.chunk_size == 0 || cmd.chunk_size > MAX_PRUNE_CHUNK_SIZE {
        let msg = format!("'--chunk-size' must be between 1 and {MAX_PRUNE_CHUNK_SIZE}.");
        return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
    }

    let env_cfg = match laravel::resolve::<PruneRetentionConfig>().await {
        Ok(cfg) => (*cfg).clone(),
        Err(_) => PruneRetentionConfig::from_process_env(),
    };

    let autosaves_days = match resolve_retention_days(cmd.autosaves_days, &env_cfg.autosaves_days) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };
    let webhooks_days =
        match resolve_retention_days(cmd.webhooks_days, &env_cfg.webhook_deliveries_days) {
            Ok(days) => days,
            Err(msg) => {
                return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
            }
        };
    let audit_days = match resolve_retention_days(cmd.audit_days, &env_cfg.audit_logs_days) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };
    let ai_conversations_days = match resolve_retention_days(
        cmd.ai_conversations_days,
        &env_cfg.ai_conversations_days,
    ) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };
    let git_syncs_days = match resolve_retention_days(cmd.git_syncs_days, &env_cfg.git_syncs_days) {
        Ok(days) => days,
        Err(msg) => {
            return emit_prune_error(console, cmd.json, cmd.dry_run, cmd.chunk_size, &msg);
        }
    };

    let (draft_autosaves, webhook_deliveries, audit_logs, ai_conversations, git_sync_runs) =
        match run_prune_tables(
            autosaves_days,
            webhooks_days,
            audit_days,
            ai_conversations_days,
            git_syncs_days,
            cmd.chunk_size,
            cmd.dry_run,
        )
        .await
        {
            Ok(summaries) => summaries,
            Err(err) => {
                return emit_prune_error(
                    console,
                    cmd.json,
                    cmd.dry_run,
                    cmd.chunk_size,
                    &format!("Database pruning failed: {err}"),
                );
            }
        };

    let form_submissions = match laravel::resolve::<AppState>().await {
        Ok(state) => {
            let _ = crate::services::git_automation::prune_orphaned_git_staging_objects(
                &state,
                cmd.dry_run,
            )
            .await;
            let graph = state.content_store.load();
            match FormSubmissionService::prune_retention(
                state.form_uploads.as_ref(),
                &graph,
                cmd.dry_run,
            )
            .await
            {
                Ok(summary) => summary,
                Err(err) => {
                    return emit_prune_error(
                        console,
                        cmd.json,
                        cmd.dry_run,
                        cmd.chunk_size,
                        &format!("Form submission pruning failed: {err}"),
                    );
                }
            }
        }
        Err(_) => FormPruneSummary::default(),
    };

    let report = MaintenancePruneReport {
        ok: true,
        error: None,
        dry_run: cmd.dry_run,
        chunk_size: cmd.chunk_size,
        draft_autosaves,
        webhook_deliveries,
        audit_logs,
        ai_conversations,
        git_sync_runs,
        form_submissions,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize prune report: {err}"))
        })?;
        console.line(payload);
    } else {
        let verb = if report.dry_run {
            "Would prune"
        } else {
            "Pruned"
        };
        console.info(format!(
            "{verb} {} draft autosave(s), {} webhook delivery row(s), {} audit log(s), {} AI conversation(s), {} Git sync run(s), and {} form submission(s) ({} spam, {} ephemeral file(s)) (chunk_size={}).",
            report.draft_autosaves.rows,
            report.webhook_deliveries.rows,
            report.audit_logs.rows,
            report.ai_conversations.rows,
            report.git_sync_runs.rows,
            report.form_submissions.submissions_deleted,
            report.form_submissions.spam_deleted,
            report.form_submissions.ephemeral_files_deleted,
            report.chunk_size,
        ));
    }

    Ok(0)
}

async fn run_prune_tables(
    autosaves_days: u64,
    webhooks_days: u64,
    audit_days: u64,
    ai_conversations_days: u64,
    git_syncs_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<(
    PruneTableSummary,
    PruneTableSummary,
    PruneTableSummary,
    PruneTableSummary,
    PruneTableSummary,
)> {
    let conn = db::default_connection()?;

    let draft_autosaves = if conn.schema().has_table("draft_autosaves").await? {
        prune_draft_autosaves(autosaves_days, chunk_size, dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: autosaves_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let webhook_deliveries = if conn.schema().has_table("webhook_deliveries").await? {
        prune_webhook_deliveries(webhooks_days, chunk_size, dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: webhooks_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let audit_logs = if conn.schema().has_table("audit_logs").await? {
        prune_audit_logs(audit_days, chunk_size, dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: audit_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let ai_conversations = if conn.schema().has_table("agent_conversations").await? {
        let has_messages_table = conn
            .schema()
            .has_table("agent_conversation_messages")
            .await?;
        prune_ai_conversations(ai_conversations_days, chunk_size, dry_run, has_messages_table)
            .await?
    } else {
        PruneTableSummary {
            retention_days: ai_conversations_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    let git_sync_runs = if conn.schema().has_table("git_sync_runs").await? {
        prune_git_sync_runs(git_syncs_days, chunk_size, dry_run).await?
    } else {
        PruneTableSummary {
            retention_days: git_syncs_days,
            table_present: false,
            ..PruneTableSummary::default()
        }
    };

    Ok((
        draft_autosaves,
        webhook_deliveries,
        audit_logs,
        ai_conversations,
        git_sync_runs,
    ))
}

fn emit_prune_error(
    console: &mut Console,
    as_json: bool,
    dry_run: bool,
    chunk_size: u64,
    message: &str,
) -> laravel::Result<u8> {
    if as_json {
        let report = MaintenancePruneReport {
            ok: false,
            error: Some(message.to_owned()),
            dry_run,
            chunk_size,
            draft_autosaves: PruneTableSummary::default(),
            webhook_deliveries: PruneTableSummary::default(),
            audit_logs: PruneTableSummary::default(),
            ai_conversations: PruneTableSummary::default(),
            git_sync_runs: PruneTableSummary::default(),
            form_submissions: FormPruneSummary::default(),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize prune error report: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(message);
    }
    Ok(1)
}

fn parse_retention_env_value(
    raw: Option<&str>,
    env_key: &str,
    default_days: u64,
) -> Result<u64, String> {
    let Some(raw_val) = raw else {
        return Ok(default_days);
    };
    let trimmed = raw_val.trim();
    if trimmed.is_empty() {
        return Ok(default_days);
    }
    trimmed.parse::<u64>().map_err(|_| {
        format!(
            "Invalid value '{trimmed}' for {env_key}: expected a non-negative integer number of days (or 0 to disable pruning)."
        )
    })
}

fn resolve_retention_days(
    flag: Option<u64>,
    env_value: &Result<u64, String>,
) -> Result<u64, String> {
    if let Some(days) = flag {
        return Ok(days);
    }
    env_value.clone()
}

fn cutoff_timestamp(days: u64) -> Timestamp {
    let clamped = i64::try_from(days.min(36_500)).unwrap_or(36_500);
    laravel::now().minus(clamped.days()).timestamp()
}

async fn prune_draft_autosaves(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = DraftAutosave::query()
        .filter(DraftAutosave::updated_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            // Re-assert `updated_at < cutoff` on the DELETE itself so an editor saving a stale
            // draft between the chunk SELECT and DELETE can never lose their freshly updated work.
            let deleted = DraftAutosave::query()
                .filter(DraftAutosave::id.is_in(ids))
                .filter(DraftAutosave::updated_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_git_sync_runs(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = GitSyncRun::query()
        .filter(GitSyncRun::created_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            let deleted = GitSyncRun::query()
                .filter(GitSyncRun::id.is_in(ids))
                .filter(GitSyncRun::created_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_webhook_deliveries(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = WebhookDelivery::query()
        .filter(WebhookDelivery::created_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            let deleted = WebhookDelivery::query()
                .filter(WebhookDelivery::id.is_in(ids))
                .filter(WebhookDelivery::created_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

async fn prune_audit_logs(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    let cutoff = cutoff_timestamp(retention_days);
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;
    let mut stream = AuditLog::query()
        .filter(AuditLog::created_at.lt(cutoff))
        .chunk_by_id(chunk_size);

    while let Some(batch) = stream.try_next().await? {
        if batch.is_empty() {
            continue;
        }
        chunks += 1;
        let ids: Vec<i64> = batch.iter().map(|row| row.id).collect();
        if dry_run {
            rows_pruned += batch.len() as u64;
        } else {
            let deleted = AuditLog::query()
                .filter(AuditLog::id.is_in(ids))
                .filter(AuditLog::created_at.lt(cutoff))
                .delete()
                .await?;
            rows_pruned += deleted;
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

/// Maximum conversation IDs bound in a single `IN (...)` clause so SQLite never approaches
/// `SQLITE_MAX_VARIABLE_NUMBER` even when `--chunk-size` is set high.
const MAX_AI_CONVERSATION_BATCH_SIZE: u64 = 500;

/// Sentinel error returned inside a batch transaction when a conversation's `updated_at` was
/// bumped concurrently between the batch SELECT and parent DELETE on SQLite, rolling back the
/// child message deletions so the batch can be safely re-evaluated.
#[derive(Debug)]
struct ConversationResumedRace;

impl std::fmt::Display for ConversationResumedRace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AI conversation updated concurrently during prune batch")
    }
}

impl std::error::Error for ConversationResumedRace {}

async fn prune_ai_conversations(
    retention_days: u64,
    chunk_size: u64,
    dry_run: bool,
    has_messages_table: bool,
) -> laravel::Result<PruneTableSummary> {
    if retention_days == 0 {
        return Ok(PruneTableSummary {
            retention_days: 0,
            rows: 0,
            chunks: 0,
            table_present: true,
        });
    }

    #[derive(db::FromRow)]
    struct ConvIdRow {
        id: String,
    }

    // Match exact 24h-day UTC subtraction across both dry-run and destructive passes.
    let clamped = i64::try_from(retention_days.min(36_500)).unwrap_or(36_500);
    let now_utc = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
    let cutoff = crate::compat::workflow::chrono_to_jiff(
        now_utc - chrono::Duration::days(clamped),
    )?;

    let batch_limit = chunk_size.clamp(1, MAX_AI_CONVERSATION_BATCH_SIZE);
    let mut last_id: Option<String> = None;
    let mut rows_pruned = 0u64;
    let mut chunks = 0u64;

    loop {
        let mut query = db::table("agent_conversations")
            .select(["id"])
            .filter(db::col("updated_at").lt(cutoff))
            .order_by(db::col("id").asc())
            .limit(batch_limit);
        if let Some(ref cursor) = last_id {
            query = query.filter(db::col("id").gt(cursor.as_str()));
        }
        let batch: Vec<ConvIdRow> = query.get().await?;
        if batch.is_empty() {
            break;
        }
        chunks += 1;
        last_id = batch.last().map(|r| r.id.clone());
        let candidate_ids: Vec<String> = batch.into_iter().map(|r| r.id).collect();

        if dry_run {
            rows_pruned += candidate_ids.len() as u64;
            continue;
        }

        // Delete messages + parent conversations atomically per chunk inside `db::transaction`,
        // re-asserting `updated_at < cutoff` with `lock_for_update()` (Postgres row lock; no-op
        // on SQLite) and rolling back + retrying once if a SQLite race detects a resumed row.
        for attempt in 0..2 {
            let batch_ids = candidate_ids.clone();
            let tx_result = db::transaction(async move |_tx| {
                let still_expired: Vec<ConvIdRow> = db::table("agent_conversations")
                    .select(["id"])
                    .filter(db::col("id").is_in(batch_ids))
                    .filter(db::col("updated_at").lt(cutoff))
                    .order_by(db::col("id").asc())
                    .lock_for_update()
                    .get()
                    .await?;
                if still_expired.is_empty() {
                    return Ok::<_, laravel::Error>(0u64);
                }

                let confirmed_ids: Vec<String> = still_expired.into_iter().map(|r| r.id).collect();
                if has_messages_table {
                    db::table("agent_conversation_messages")
                        .filter(db::col("conversation_id").is_in(confirmed_ids.clone()))
                        .delete()
                        .await?;
                }

                let deleted = db::table("agent_conversations")
                    .filter(db::col("id").is_in(confirmed_ids.clone()))
                    .filter(db::col("updated_at").lt(cutoff))
                    .delete()
                    .await?;

                // If fewer parent rows were deleted than expected, verify none of those IDs were
                // resumed concurrently (still present with `updated_at >= cutoff`). If one was
                // resumed, abort this transaction so its messages are rolled back intact!
                if deleted < confirmed_ids.len() as u64 {
                    let resumed = db::table("agent_conversations")
                        .filter(db::col("id").is_in(confirmed_ids))
                        .count()
                        .await?;
                    if resumed > 0 {
                        return Err(laravel::Error::from(ConversationResumedRace));
                    }
                }

                Ok::<_, laravel::Error>(deleted)
            })
            .await;

            match tx_result {
                Ok(deleted) => {
                    rows_pruned += deleted;
                    break;
                }
                Err(err) if err.is::<ConversationResumedRace>() && attempt == 0 => {
                    continue;
                }
                Err(err) if err.is::<ConversationResumedRace>() => {
                    // Still actively being resumed on retry; skip safely without deleting it.
                    break;
                }
                Err(err) => return Err(err),
            }
        }
    }

    Ok(PruneTableSummary {
        retention_days,
        rows: rows_pruned,
        chunks,
        table_present: true,
    })
}

#[cfg(test)]
mod tests {
    use laravel::testing::prelude::*;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn maintenance_prune_lock_contention_preserves_json_stdout_contract_and_exits_1() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1wcnVuZS1sb2NrLWtleS0zMmJ5dGU=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        let (owner_tx, owner_rx) = tokio::sync::oneshot::channel::<()>();
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();
        let app_for_lock = app.clone();
        let holder = tokio::spawn(async move {
            app_for_lock
                .scope(async move || {
                    let lock = laravel::cache::lock(PRUNE_ISOLATION_LOCK_KEY, 5.minutes())
                        .expect("create prune lock");
                    assert!(lock.acquire().await.expect("acquire prune lock"));
                    let _ = acquired_tx.send(());
                    let _ = owner_rx.await;
                    let _ = lock.release().await;
                })
                .await;
        });

        acquired_rx.await.expect("lock acquired");

        // 1. `--json` contention MUST exit 1 and emit strictly valid JSON to stdout.
        let blocked_json = app.command("maintenance:prune --json").await;
        blocked_json.assert_exit_code(1);
        assert!(
            blocked_json.error_output().is_empty(),
            "expected empty stderr in --json mode, got: {:?}",
            blocked_json.error_output()
        );
        let report: MaintenancePruneReport = serde_json::from_str(blocked_json.output())
            .expect("contended maintenance:prune --json must emit valid JSON");
        assert!(!report.ok);
        assert!(
            report
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("already running")
        );

        // 2. Non-JSON contention exits 1 with the human message.
        let blocked_plain = app.command("maintenance:prune").await;
        blocked_plain
            .assert_exit_code(1)
            .assert_output_contains("The [maintenance:prune] command is already running.");

        let _ = owner_tx.send(());
        holder.await.expect("lock holder finished");

        // 3. After release, command succeeds cleanly with valid JSON.
        let ok = app.command("maintenance:prune --json").await;
        ok.assert_successful();
        let ok_report: MaintenancePruneReport =
            serde_json::from_str(ok.output()).expect("valid json after lock release");
        assert!(ok_report.ok);
        assert!(ok_report.error.is_none());
    }

    #[tokio::test]
    async fn prune_ai_conversations_chunks_transactionally_and_preserves_fresh_conversations() {
        let dir = TempDir::new().expect("temp dir");
        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1wcnVuZS1jb252LWtleS0zMmJ5dGU=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        app.scope(async || {
            let now_utc = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
                .expect("now utc");
            let old_ts =
                crate::compat::workflow::chrono_to_jiff(now_utc - chrono::Duration::days(45))
                    .expect("old ts");
            let fresh_ts =
                crate::compat::workflow::chrono_to_jiff(now_utc - chrono::Duration::days(2))
                    .expect("fresh ts");

            // Insert 5 expired conversations (each with 2 messages) + 2 fresh conversations (each with 1 message).
            for i in 0..5 {
                let id = format!("conv-expired-{i:02}");
                db::table("agent_conversations")
                    .insert(db::values! {
                        id: id.as_str(),
                        participant_type: "users",
                        participant_id: "1",
                        title: "Old chat",
                        created_at: old_ts,
                        updated_at: old_ts,
                    })
                    .await
                    .expect("insert expired conversation");
                for m in 0..2 {
                    db::table("agent_conversation_messages")
                        .insert(db::values! {
                            conversation_id: id.as_str(),
                            agent: "StokeEditorialAgent",
                            role: "user",
                            status: "completed",
                            content: format!("old msg {m}"),
                            payload: "{}",
                            created_at: old_ts,
                        })
                        .await
                        .expect("insert expired msg");
                }
            }
            for i in 0..2 {
                let id = format!("conv-fresh-{i:02}");
                db::table("agent_conversations")
                    .insert(db::values! {
                        id: id.as_str(),
                        participant_type: "users",
                        participant_id: "1",
                        title: "Recent chat",
                        created_at: fresh_ts,
                        updated_at: fresh_ts,
                    })
                    .await
                    .expect("insert fresh conversation");
                db::table("agent_conversation_messages")
                    .insert(db::values! {
                        conversation_id: id.as_str(),
                        agent: "StokeEditorialAgent",
                        role: "user",
                        status: "completed",
                        content: "fresh msg",
                        payload: "{}",
                        created_at: fresh_ts,
                    })
                    .await
                    .expect("insert fresh msg");
            }
        })
        .await;

        // Dry-run with `--chunk-size 2` reports 5 eligible rows across 3 chunks without deleting.
        let dry = app
            .command("maintenance:prune --ai-conversations-days 30 --chunk-size 2 --dry-run --json")
            .await;
        dry.assert_successful();
        let dry_report: MaintenancePruneReport =
            serde_json::from_str(dry.output()).expect("dry run json");
        assert!(dry_report.ok);
        assert_eq!(dry_report.ai_conversations.rows, 5);
        assert_eq!(dry_report.ai_conversations.chunks, 3);

        // Real run deletes all 5 expired conversations & their 10 messages, preserving the 2 fresh ones.
        let run = app
            .command("maintenance:prune --ai-conversations-days 30 --chunk-size 2 --json")
            .await;
        run.assert_successful();
        let report: MaintenancePruneReport =
            serde_json::from_str(run.output()).expect("real prune json");
        assert!(report.ok);
        assert_eq!(report.ai_conversations.rows, 5);
        assert_eq!(report.ai_conversations.chunks, 3);

        app.scope(async || {
            let remaining_convs = db::table("agent_conversations")
                .count()
                .await
                .expect("count convs");
            let remaining_msgs = db::table("agent_conversation_messages")
                .count()
                .await
                .expect("count msgs");
            assert_eq!(remaining_convs, 2);
            assert_eq!(remaining_msgs, 2);
        })
        .await;
    }
}
