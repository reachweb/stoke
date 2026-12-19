//! Durable workflow compatibility adapter for Stoke editorial approvals and scheduled tasks.
//!
//! Isolates Stoke from `laravel::workflow` 0.1.x churn:
//! - Maps `#[non_exhaustive] laravel::workflow::Status` into Stoke's own [`WorkflowRunStatus`].
//! - Provides lossless nanosecond-precision conversion between `chrono::DateTime<Utc>` (used in
//!   pure `stoke-core` domain structs) and `laravel::time::Timestamp` (`jiff`, used by `Run` and
//!   database models).
//! - Standardizes typed editorial review tokens ([`review_token`]) and run control operations
//!   ([`WorkflowController`]).

use chrono::{DateTime, Utc};
use laravel::time::Timestamp;
use laravel::workflow::{self, Resumed, RunId, RunInfo, Status, Token};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const NANOS_PER_SECOND: i128 = 1_000_000_000;

/// Stoke-owned workflow run status enum decoupled from `#[non_exhaustive] laravel::workflow::Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// Thin async controller over `laravel::workflow::{find, waiting_for, resume, cancel}`.
///
/// Keeps HTTP handlers, MCP tools, and editorial services decoupled from raw 0.1.x workflow store
/// APIs.
pub struct WorkflowController;

impl WorkflowController {
    /// Look up the current [`WorkflowRunStatus`] for `run_id`, or `Ok(None)` if no run exists.
    pub async fn status(run_id: RunId) -> laravel::Result<Option<WorkflowRunStatus>> {
        Ok(workflow::find(run_id).await?.map(|info| info.status().into()))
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
