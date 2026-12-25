//! Durable workflow compatibility adapter for Stoke editorial approvals and scheduled tasks.
//!
//! Isolates Stoke from `laravel::workflow` 0.x churn:
//! - Maps `#[non_exhaustive] laravel::workflow::Status` into Stoke's own [`WorkflowRunStatus`].
//! - Provides lossless nanosecond-precision conversion between `chrono::DateTime<Utc>` (used in
//!   pure `stoke-core` domain structs) and `laravel::time::Timestamp` (`jiff`, used by `Run` and
//!   database models).
//! - Standardizes typed editorial review tokens ([`review_token`]) and run control operations
//!   ([`WorkflowController`]).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use laravel::time::Timestamp;
use laravel::workflow::{self, Resumed, RunId, RunInfo, RunSummary, Status, Token};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const NANOS_PER_SECOND: i128 = 1_000_000_000;

/// Stoke-owned workflow run status enum decoupled from `#[non_exhaustive] laravel::workflow::Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    /// Run has been created and is waiting for its first advance.
    Pending,
    /// Worker is currently advancing the run.
    Running,
    /// Run is sleeping, waiting on an external token, or awaiting step backoff.
    Waiting,
    /// Workflow `handle` returned successfully.
    Completed,
    /// Workflow returned a permanent error or violated determinism rules.
    Failed,
    /// Run was cancelled externally.
    Cancelled,
    /// Unrecognized status introduced by a newer `laravel-rust` release.
    Unknown,
}

impl WorkflowRunStatus {
    /// Whether this status represents a terminal state that will not advance again.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// Convert into `laravel::workflow::Status`, returning `None` for [`Self::Unknown`].
    #[must_use]
    pub const fn to_laravel_status(self) -> Option<Status> {
        match self {
            Self::Pending => Some(Status::Pending),
            Self::Running => Some(Status::Running),
            Self::Waiting => Some(Status::Waiting),
            Self::Completed => Some(Status::Completed),
            Self::Failed => Some(Status::Failed),
            Self::Cancelled => Some(Status::Cancelled),
            Self::Unknown => None,
        }
    }

    /// Canonical snake_case wire label matching JSON serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

/// Filter options for [`WorkflowController::list_runs`] decoupled from `laravel::workflow::PendingRuns`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowRunFilter {
    /// Restrict results to a single registered workflow name (e.g. `"stoke.scheduled_publish"`).
    pub workflow: Option<String>,
    /// Restrict results to runs in this status.
    pub status: Option<WorkflowRunStatus>,
    /// Require every `(key, value)` attribute pair on matching runs.
    pub attributes: BTreeMap<String, String>,
    /// Maximum number of runs to return (defaults to `laravel::workflow::runs()`'s 50).
    pub limit: Option<usize>,
}

impl WorkflowRunFilter {
    /// Create an empty filter returning the newest workflow runs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Filter runs by registered workflow name.
    #[must_use]
    pub fn workflow(mut self, name: impl Into<String>) -> Self {
        self.workflow = Some(name.into());
        self
    }

    /// Filter runs by [`WorkflowRunStatus`].
    #[must_use]
    pub const fn status(mut self, status: WorkflowRunStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// Require a specific workflow attribute key/value pair.
    #[must_use]
    pub fn attribute(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes.insert(name.into(), value.into());
        self
    }

    /// Cap the number of returned runs.
    #[must_use]
    pub const fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Stoke-owned summary of a durable workflow run mapped from `laravel::workflow::RunSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummary {
    pub id: String,
    pub workflow: String,
    pub status: WorkflowRunStatus,
    pub attributes: BTreeMap<String, String>,
    pub wake_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl TryFrom<RunSummary> for WorkflowRunSummary {
    type Error = laravel::Error;

    fn try_from(summary: RunSummary) -> laravel::Result<Self> {
        Ok(Self {
            id: summary.id.to_string(),
            workflow: summary.workflow,
            status: summary.status.into(),
            attributes: summary.attributes,
            wake_at: summary.wake_at.map(jiff_to_chrono).transpose()?,
            created_at: jiff_to_chrono(summary.created_at)?,
            finished_at: summary.finished_at.map(jiff_to_chrono).transpose()?,
        })
    }
}

impl From<Status> for WorkflowRunStatus {
    fn from(status: Status) -> Self {
        match status.as_str() {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Unknown,
        }
    }
}

/// Convert a `chrono::DateTime<Utc>` into a `laravel::time::Timestamp` (`jiff`) for
/// `Run::sleep_until(...)` and `#[model]` columns.
///
/// Uses `i128` epoch nanoseconds to preserve full range and exact subsecond precision, including
/// pre-1970 timestamps.
pub fn chrono_to_jiff(dt: DateTime<Utc>) -> laravel::Result<Timestamp> {
    let subsec = i128::from(dt.timestamp_subsec_nanos().min(999_999_999));
    let nanos = i128::from(dt.timestamp())
        .checked_mul(NANOS_PER_SECOND)
        .and_then(|secs| secs.checked_add(subsec))
        .ok_or_else(|| laravel::Error::msg("chrono timestamp overflowed i128 nanoseconds"))?;

    Timestamp::from_nanosecond(nanos)
        .map_err(|err| laravel::Error::msg(format!("timestamp out of jiff range: {err}")))
}

/// Convert a `laravel::time::Timestamp` (`jiff`) into a `chrono::DateTime<Utc>`.
///
/// Uses Euclidean division over `i128` nanoseconds so pre-1970 timestamps round-trip losslessly.
pub fn jiff_to_chrono(ts: Timestamp) -> laravel::Result<DateTime<Utc>> {
    let nanos = ts.as_nanosecond();
    let secs = i64::try_from(nanos.div_euclid(NANOS_PER_SECOND))
        .map_err(|err| laravel::Error::msg(format!("jiff timestamp seconds out of i64 range: {err}")))?;
    let subsec = u32::try_from(nanos.rem_euclid(NANOS_PER_SECOND))
        .map_err(|err| laravel::Error::msg(format!("jiff subsecond nanos out of u32 range: {err}")))?;

    DateTime::<Utc>::from_timestamp(secs, subsec)
        .ok_or_else(|| laravel::Error::msg("timestamp out of chrono DateTime<Utc> range"))
}

/// Construct a strongly typed resume [`Token`] for a Stoke editorial review workflow.
#[must_use]
pub fn review_token<T: Serialize + DeserializeOwned>(review_id: i64) -> Token<T> {
    Token::new(format!("stoke.editorial_review.{review_id}"))
}

/// Thin async controller over `laravel::workflow::{find, runs, retry, waiting_for, resume, cancel}`.
///
/// Keeps HTTP handlers, MCP tools, and editorial services decoupled from raw 0.x workflow store
/// APIs.
pub struct WorkflowController;

impl WorkflowController {
    /// Look up full [`RunInfo`] for `run_id`, or `Ok(None)` if no run exists.
    pub async fn find(run_id: RunId) -> laravel::Result<Option<RunInfo>> {
        workflow::find(run_id).await
    }

    /// Reads the journaled output of a completed step.
    ///
    /// `RunInfo` lists steps without their output, so this queries the `workflow_steps` table of the
    /// `database` workflow store (created by `laravel::workflow::tables!()`). Returns `Ok(None)` when
    /// the step has no recorded output there or it doesn't decode as `T`.
    pub async fn step_output<T: DeserializeOwned>(
        run_id: RunId,
        step: &str,
    ) -> laravel::Result<Option<T>> {
        #[derive(laravel::db::FromRow)]
        struct StepOutputRow {
            output: Option<String>,
        }

        let row: Option<StepOutputRow> = laravel::db::table("workflow_steps")
            .select(["output"])
            .filter(laravel::db::col("run_id").eq(run_id.to_string()))
            .filter(laravel::db::col("kind").eq("step"))
            .filter(laravel::db::col("name").eq(step))
            .first()
            .await?;
        Ok(row
            .and_then(|row| row.output)
            .and_then(|output| serde_json::from_str(&output).ok()))
    }

    /// Look up the current [`WorkflowRunStatus`] for `run_id`, or `Ok(None)` if no run exists.
    pub async fn status(run_id: RunId) -> laravel::Result<Option<WorkflowRunStatus>> {
        Ok(workflow::find(run_id).await?.map(|info| info.status().into()))
    }

    /// List durable workflow run summaries matching `filter`, newest first (`workflow::runs()`).
    pub async fn list_runs(filter: WorkflowRunFilter) -> laravel::Result<Vec<WorkflowRunSummary>> {
        let mut query = workflow::runs();
        if let Some(workflow_name) = filter.workflow {
            query = query.workflow(workflow_name);
        }
        if let Some(status) = filter.status {
            let Some(laravel_status) = status.to_laravel_status() else {
                // Fail closed: an unrecognized status can never match a stored run.
                return Ok(Vec::new());
            };
            query = query.status(laravel_status);
        }
        for (key, value) in filter.attributes {
            query = query.attribute(key, value);
        }
        if let Some(limit) = filter.limit {
            query = query.limit(limit);
        }

        let runs = query.await?;
        runs.into_iter().map(WorkflowRunSummary::try_from).collect()
    }

    /// Requeue a failed workflow run (`workflow::retry`), keeping completed steps and resetting
    /// failed steps' attempts.
    ///
    /// Returns `Ok(true)` if requeued, or `Ok(false)` if the run does not exist, is not in
    /// `Failed` state, or was purged on completion/failure.
    pub async fn retry(run_id: RunId) -> laravel::Result<bool> {
        workflow::retry(run_id).await
    }

    /// Parses a workflow run ID string and requeues it via [`Self::retry`].
    ///
    /// Returns `Ok(None)` if `raw_run_id` is empty or malformed, `Ok(Some(true))` if requeued,
    /// or `Ok(Some(false))` if missing, non-failed, or purged.
    pub async fn retry_by_id_str(raw_run_id: &str) -> laravel::Result<Option<bool>> {
        let trimmed = raw_run_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Ok(run_id) = trimmed.parse::<RunId>() else {
            return Ok(None);
        };
        Self::retry(run_id).await.map(Some)
    }

    /// Find the active run currently waiting on `token`, if any.
    pub async fn waiting_for(token: impl AsRef<str>) -> laravel::Result<Option<RunInfo>> {
        workflow::waiting_for(token).await
    }

    /// Deliver a typed `payload` to the run that owns `token`.
    ///
    /// Returns `Ok(true)` if the signal was delivered or queued for commit, or `Ok(false)` if no
    /// active run owns `token`.
    pub async fn resume_typed<T: Serialize + Send + 'static>(
        token: Token<T>,
        payload: T,
    ) -> laravel::Result<bool> {
        Ok(matches!(
            workflow::resume(token, payload).await?,
            Resumed::Delivered | Resumed::Pending
        ))
    }

    /// Cancel an active workflow run with an audit `reason`.
    ///
    /// Returns `Ok(true)` if the run was cancelled, or `Ok(false)` if it was missing or already
    /// in a terminal state.
    pub async fn cancel(run_id: RunId, reason: impl Into<String>) -> laravel::Result<bool> {
        workflow::cancel(run_id).reason(reason).await
    }

    /// Parses a persisted workflow run ID string and best-effort cancels the corresponding run.
    ///
    /// Returns `Ok(true)` if the run existed and was cancelled, or `Ok(false)` if the ID was
    /// absent/malformed or the run was already terminal.
    pub async fn cancel_by_id_str(
        raw_run_id: Option<&str>,
        reason: impl Into<String>,
    ) -> laravel::Result<bool> {
        let Some(trimmed) = raw_run_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let Ok(run_id) = trimmed.parse::<RunId>() else {
            return Ok(false);
        };
        Self::cancel(run_id, reason).await
    }

    /// Parses a persisted workflow run ID string and fetches its current [`WorkflowRunStatus`].
    pub async fn status_by_id_str(
        raw_run_id: Option<&str>,
    ) -> laravel::Result<Option<WorkflowRunStatus>> {
        let Some(trimmed) = raw_run_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Ok(run_id) = trimmed.parse::<RunId>() else {
            return Ok(None);
        };
        Self::status(run_id).await
    }
}
