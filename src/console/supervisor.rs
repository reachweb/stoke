//! Shared child-process supervisor used by `stoke dev` and `stoke serve --worker` (`T12.8`).
//!
//! Provides process-group isolation on Unix, prefixed log forwarding, bounded exponential restart
//! backoff, a rapid-crash circuit breaker, and concurrent `SIGTERM` -> grace -> `SIGKILL`
//! teardown without leaking orphan children.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Maximum buffered bytes per forwarded child output line before flushing a partial chunk.
const MAX_SUPERVISOR_LOG_LINE_BYTES: usize = 64 * 1024;

/// Default initial restart delay after an unexpected child exit.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// Default maximum restart delay cap (exponential `1s -> 2s -> 4s -> 8s -> 16s -> 30s`).
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Default window within which a non-zero exit counts as a rapid startup crash.
pub const DEFAULT_RAPID_CRASH_WINDOW: Duration = Duration::from_secs(3);

/// Default consecutive rapid crashes before the circuit breaker halts restarts.
pub const DEFAULT_MAX_RAPID_CRASHES: u32 = 5;

/// How a supervised child's stdout/stderr should be routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildLogMode {
    /// Pipe stdout/stderr and prefix every line with `[label] `.
    Prefixed(&'static str),
    /// Inherit the parent process's stdout and stderr directly.
    Inherit,
}

/// Restart & rapid-crash circuit-breaker policy for a supervised child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    /// When `false`, the child runs once and is not restarted if it exits on its own.
    pub enabled: bool,
    /// Starting backoff delay on unexpected exit.
    pub initial_backoff: Duration,
    /// Upper cap on exponential backoff delay.
    pub max_backoff: Duration,
    /// Non-zero exits faster than this duration increment the rapid-crash counter.
    pub rapid_crash_window: Duration,
    /// Stop restarting after this many consecutive rapid non-zero exits.
    pub max_rapid_crashes: u32,
}

impl RestartPolicy {
    /// Disables automatic restarts (used by `stoke dev`).
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            rapid_crash_window: DEFAULT_RAPID_CRASH_WINDOW,
            max_rapid_crashes: DEFAULT_MAX_RAPID_CRASHES,
        }
    }

    /// Standard daemon restart policy (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`, circuit breaker at
    /// `5` consecutive non-zero exits within `3s`).
    #[must_use]
    pub const fn daemon() -> Self {
        Self {
            enabled: true,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            rapid_crash_window: DEFAULT_RAPID_CRASH_WINDOW,
            max_rapid_crashes: DEFAULT_MAX_RAPID_CRASHES,
        }
    }

    /// Computes capped exponential backoff for 0-indexed `attempt`.
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Specification for a single child process managed by [`ChildSupervisor`].
#[derive(Debug, Clone)]
pub struct SupervisedChildSpec {
    /// Human-readable label used in logs and diagnostics.
    pub label: &'static str,
    /// Executable path or binary name.
    pub program: PathBuf,
    /// Command-line arguments passed to `program`.
    pub args: Vec<String>,
    /// Optional working directory override.
    pub cwd: Option<PathBuf>,
    /// Additional environment variable overrides applied to the child.
    pub env: Vec<(String, String)>,
    /// Log routing mode (`Prefixed` or `Inherit`).
    pub log_mode: ChildLogMode,
    /// Restart & circuit-breaker policy.
    pub restart: RestartPolicy,
}

/// Terminal reason why a supervised child's monitoring task exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorStopReason {
    /// Shutdown was requested by the supervisor.
    Shutdown,
    /// Child exited on its own with restarts disabled.
    Exited(Option<i32>),
    /// Child could not be spawned (and restarts were disabled).
    SpawnFailed,
    /// Rapid-crash circuit breaker tripped after repeated immediate non-zero exits.
    CircuitBroken { rapid_crashes: u32 },
}

/// Supervises one or more background child processes with coordinated graceful shutdown.
pub struct ChildSupervisor {
    shutdown_tx: watch::Sender<bool>,
    fatal_tx: watch::Sender<Option<(&'static str, SupervisorStopReason)>>,
    shutdown_grace: Duration,
    tasks: Vec<(&'static str, JoinHandle<SupervisorStopReason>)>,
}

impl ChildSupervisor {
    /// Creates a new supervisor whose children receive up to `shutdown_grace` after `SIGTERM`
    /// before escalating to `SIGKILL`.
    #[must_use]
    pub fn new(shutdown_grace: Duration) -> Self {
        let (shutdown_tx, _rx) = watch::channel(false);
        let (fatal_tx, _fatal_rx) = watch::channel(None);
        Self {
            shutdown_tx,
            fatal_tx,
            shutdown_grace,
            tasks: Vec::new(),
        }
    }

    /// Returns a cloneable shutdown trigger handle so callers (e.g. Axum's graceful shutdown
    /// callback) can initiate child teardown at the exact instant a termination signal arrives.
    #[must_use]
    pub fn shutdown_handle(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    /// Returns a watch receiver notified whenever any restart-enabled supervised child terminates
    /// fatally (`CircuitBroken` or `SpawnFailed`), allowing callers like `stoke serve --worker`
    /// to trigger graceful shutdown and exit non-zero so the platform restarts the container.
    #[must_use]
    pub fn fatal_exit_receiver(
        &self,
    ) -> watch::Receiver<Option<(&'static str, SupervisorStopReason)>> {
        self.fatal_tx.subscribe()
    }

    /// Signals all supervised children to terminate gracefully without waiting for completion.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Returns the number of supervised child tasks currently registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Returns `true` when no supervised children have been spawned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Spawns a background supervision task for `spec`.
    pub fn spawn(&mut self, spec: SupervisedChildSpec) {
        let label = spec.label;
        let shutdown_rx = self.shutdown_tx.subscribe();
        let fatal_tx = self.fatal_tx.clone();
        let grace = self.shutdown_grace;
        let handle = tokio::spawn(run_supervised_child(
            spec,
            None,
            shutdown_rx,
            fatal_tx,
            grace,
        ));
        self.tasks.push((label, handle));
    }

    /// Synchronously spawns the initial process for `spec`, returning an immediate I/O error if
    /// launching fails, and hands the live child off to the supervision loop.
    pub fn try_spawn(&mut self, spec: SupervisedChildSpec) -> std::io::Result<()> {
        let child = spawn_spec_command(&spec)?;
        let label = spec.label;
        let shutdown_rx = self.shutdown_tx.subscribe();
        let fatal_tx = self.fatal_tx.clone();
        let grace = self.shutdown_grace;
        let handle = tokio::spawn(run_supervised_child(
            spec,
            Some((child, Instant::now())),
            shutdown_rx,
            fatal_tx,
            grace,
        ));
        self.tasks.push((label, handle));
        Ok(())
    }

    /// Signals shutdown to all children concurrently and waits for every supervision task to stop
    /// (bounded by `max_wait` if provided, or `self.shutdown_grace + 2s`).
    pub async fn shutdown_within(
        self,
        max_wait: Option<Duration>,
    ) -> Vec<(&'static str, SupervisorStopReason)> {
        self.trigger_shutdown();
        let deadline = max_wait
            .unwrap_or_else(|| self.shutdown_grace.saturating_add(Duration::from_secs(2)));
        let started = Instant::now();
        let mut results = Vec::with_capacity(self.tasks.len());

        for (label, mut handle) in self.tasks {
            let remaining = deadline.saturating_sub(started.elapsed());
            let reason = match tokio::time::timeout(remaining, &mut handle).await {
                Ok(Ok(reason)) => reason,
                Ok(Err(_)) => SupervisorStopReason::Shutdown,
                Err(_) => {
                    handle.abort();
                    SupervisorStopReason::Shutdown
                }
            };
            results.push((label, reason));
        }

        results
    }

    /// Signals shutdown to all children concurrently and awaits clean teardown.
    pub async fn shutdown(self) -> Vec<(&'static str, SupervisorStopReason)> {
        self.shutdown_within(None).await
    }
}

fn spawn_spec_command(spec: &SupervisedChildSpec) -> std::io::Result<Child> {
    let mut cmd = Command::new(&spec.program);
    if let Some(ref cwd) = spec.cwd {
        cmd.current_dir(cwd);
    }
    // Always detach stdin so background process-group children never inherit a controlling TTY
    // and get stopped by SIGTTIN / SIGTTOU in interactive shells.
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    match spec.log_mode {
        ChildLogMode::Prefixed(_) => {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        ChildLogMode::Inherit => {
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
    }
    configure_child_process_group(&mut cmd);
    cmd.spawn()
}

/// Waits until a supervised child reports a fatal terminal stop (`CircuitBroken` or `SpawnFailed`).
/// Never resolves if all supervised children remain healthy or shut down cleanly.
pub async fn wait_for_fatal_exit(
    rx: &mut watch::Receiver<Option<(&'static str, SupervisorStopReason)>>,
) -> (&'static str, SupervisorStopReason) {
    if let Some(fatal) = *rx.borrow() {
        return fatal;
    }
    while rx.changed().await.is_ok() {
        if let Some(fatal) = *rx.borrow() {
            return fatal;
        }
    }
    std::future::pending().await
}

/// RAII child wrapper guaranteeing that if a supervision task is cancelled/dropped while the child
/// is still alive (unreaped), its entire Unix process group (`-pgid`) receives `SIGKILL`.
///
/// Queries `self.0.id()` live inside `Drop`, which Tokio automatically clears to `None` as soon as
/// the child is reaped — making `Drop` immune to PID reuse by construction.
struct GuardedChild(Child);

impl std::ops::Deref for GuardedChild {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for GuardedChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for GuardedChild {
    fn drop(&mut self) {
        #[cfg(unix)]
        signal_child_process_group(&self.0, libc::SIGKILL);
    }
}

async fn run_supervised_child(
    spec: SupervisedChildSpec,
    mut initial_child: Option<(Child, Instant)>,
    mut shutdown_rx: watch::Receiver<bool>,
    fatal_tx: watch::Sender<Option<(&'static str, SupervisorStopReason)>>,
    shutdown_grace: Duration,
) -> SupervisorStopReason {
    let mut backoff_attempt: u32 = 0;
    let mut rapid_crashes: u32 = 0;
    // Reset exponential backoff only after sustained healthy uptime (>= `max_backoff`), keeping
    // it distinct from `rapid_crash_window` so slow repeated failures (>= 3s) still back off up
    // to `max_backoff` (e.g. `1s -> 2s -> 4s -> 8s -> 16s -> 30s`).
    let backoff_reset_window = spec.restart.max_backoff.max(spec.restart.rapid_crash_window);

    loop {
        if *shutdown_rx.borrow() {
            if let Some((child, _)) = initial_child.take() {
                let mut guarded = GuardedChild(child);
                shutdown_child(&mut guarded, shutdown_grace).await;
            }
            return SupervisorStopReason::Shutdown;
        }

        let (raw_child, started) = if let Some(pair) = initial_child.take() {
            pair
        } else {
            let started = Instant::now();
            match spawn_spec_command(&spec) {
                Ok(child) => (child, started),
                Err(err) => {
                    tracing::error!(
                        target: "stoke::supervisor",
                        label = spec.label,
                        program = %spec.program.display(),
                        error = %err,
                        "failed to spawn supervised child process"
                    );
                    eprintln!(
                        "[{}] failed to start '{}': {}",
                        spec.label,
                        spec.program.display(),
                        err
                    );
                    if !spec.restart.enabled {
                        return SupervisorStopReason::SpawnFailed;
                    }
                    rapid_crashes = rapid_crashes.saturating_add(1);
                    if spec.restart.max_rapid_crashes > 0
                        && rapid_crashes >= spec.restart.max_rapid_crashes
                    {
                        tracing::error!(
                            target: "stoke::supervisor",
                            label = spec.label,
                            rapid_crashes,
                            "supervised child failed to spawn repeatedly; circuit breaker tripped"
                        );
                        eprintln!(
                            "[{}] fatal: failed to spawn {} times in a row; stopping restarts",
                            spec.label, rapid_crashes
                        );
                        let reason = SupervisorStopReason::CircuitBroken { rapid_crashes };
                        let _ = fatal_tx.send(Some((spec.label, reason)));
                        return reason;
                    }
                    let delay = spec.restart.backoff_for_attempt(backoff_attempt);
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                        return SupervisorStopReason::Shutdown;
                    }
                    continue;
                }
            }
        };

        let mut child = GuardedChild(raw_child);
        let mut log_tasks = Vec::new();
        if let ChildLogMode::Prefixed(prefix) = spec.log_mode {
            attach_prefixed_logs(&mut child, prefix, &mut log_tasks);
        }

        let exit_outcome = tokio::select! {
            status = child.wait() => Some(status),
            () = wait_for_shutdown_flag(&mut shutdown_rx) => None,
        };

        let Some(wait_result) = exit_outcome else {
            shutdown_child(&mut child, shutdown_grace).await;
            abort_log_tasks(log_tasks).await;
            return SupervisorStopReason::Shutdown;
        };

        drop(child);
        abort_log_tasks(log_tasks).await;

        if *shutdown_rx.borrow() {
            return SupervisorStopReason::Shutdown;
        }

        let elapsed = started.elapsed();
        let exit_code = wait_result.as_ref().ok().and_then(|s| s.code());
        let exited_cleanly = wait_result.as_ref().is_ok_and(|s| s.success());

        if !spec.restart.enabled {
            return SupervisorStopReason::Exited(exit_code);
        }

        if exited_cleanly {
            rapid_crashes = 0;
            backoff_attempt = 0;
            let delay = spec.restart.initial_backoff;
            tracing::info!(
                target: "stoke::supervisor",
                label = spec.label,
                delay_ms = delay.as_millis(),
                "supervised child exited cleanly; restarting after backoff"
            );
            if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                return SupervisorStopReason::Shutdown;
            }
            continue;
        }

        if elapsed < spec.restart.rapid_crash_window {
            rapid_crashes = rapid_crashes.saturating_add(1);
        } else {
            rapid_crashes = 0;
        }
        if elapsed >= backoff_reset_window {
            backoff_attempt = 0;
        }

        if spec.restart.max_rapid_crashes > 0 && rapid_crashes >= spec.restart.max_rapid_crashes {
            tracing::error!(
                target: "stoke::supervisor",
                label = spec.label,
                exit_code = ?exit_code,
                rapid_crashes,
                window_ms = spec.restart.rapid_crash_window.as_millis(),
                "supervised child crashed repeatedly within startup window; circuit breaker halted restarts"
            );
            eprintln!(
                "[{}] fatal: child exited non-zero {} times in a row within {:?}; stopping restarts",
                spec.label, rapid_crashes, spec.restart.rapid_crash_window
            );
            let reason = SupervisorStopReason::CircuitBroken { rapid_crashes };
            let _ = fatal_tx.send(Some((spec.label, reason)));
            return reason;
        }

        let delay = spec.restart.backoff_for_attempt(backoff_attempt);
        backoff_attempt = backoff_attempt.saturating_add(1);
        tracing::warn!(
            target: "stoke::supervisor",
            label = spec.label,
            exit_code = ?exit_code,
            rapid_crashes,
            delay_ms = delay.as_millis(),
            "supervised child exited unexpectedly; scheduling restart"
        );
        if sleep_or_shutdown(delay, &mut shutdown_rx).await {
            return SupervisorStopReason::Shutdown;
        }
    }
}

async fn wait_for_shutdown_flag(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    // Sender dropped -> treat as shutdown so child tasks never outlive their supervisor.
}

async fn sleep_or_shutdown(delay: Duration, rx: &mut watch::Receiver<bool>) -> bool {
    if *rx.borrow() {
        return true;
    }
    tokio::select! {
        () = tokio::time::sleep(delay) => *rx.borrow(),
        () = wait_for_shutdown_flag(rx) => true,
    }
}

async fn abort_log_tasks(tasks: Vec<JoinHandle<()>>) {
    // Allow a brief flush for trailing output lines before aborting any wedged readers.
    for mut handle in tasks {
        if tokio::time::timeout(Duration::from_millis(50), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
        }
    }
}

/// Pipes `child`'s stdout and stderr into prefixed `[label] ` lines.
pub fn attach_prefixed_logs(
    child: &mut Child,
    label: &'static str,
    tasks: &mut Vec<JoinHandle<()>>,
) {
    if let Some(stdout) = child.stdout.take() {
        tasks.push(spawn_stream_forwarder(stdout, label, false));
    }
    if let Some(stderr) = child.stderr.take() {
        tasks.push(spawn_stream_forwarder(stderr, label, true));
    }
}

fn emit_prefixed_line(label: &str, bytes: &[u8], is_stderr: bool) {
    let trimmed = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let text = String::from_utf8_lossy(trimmed);
    let formatted = format!("[{label}] {text}\n");
    if is_stderr {
        let mut handle = std::io::stderr().lock();
        let _ = handle.write_all(formatted.as_bytes());
    } else {
        let mut handle = std::io::stdout().lock();
        let _ = handle.write_all(formatted.as_bytes());
    }
}

fn spawn_stream_forwarder<R>(mut reader: R, label: &'static str, is_stderr: bool) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 8192];
        let mut line_buf: Vec<u8> = Vec::with_capacity(1024);

        loop {
            match reader.read(&mut chunk).await {
                Ok(0) => {
                    if !line_buf.is_empty() {
                        emit_prefixed_line(label, &line_buf, is_stderr);
                        line_buf.clear();
                    }
                    break;
                }
                Ok(n) => {
                    let mut slice = &chunk[..n];
                    while !slice.is_empty() {
                        if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
                            let take = nl_pos.min(
                                MAX_SUPERVISOR_LOG_LINE_BYTES.saturating_sub(line_buf.len()),
                            );
                            line_buf.extend_from_slice(&slice[..take]);
                            emit_prefixed_line(label, &line_buf, is_stderr);
                            line_buf.clear();
                            if take < nl_pos {
                                // Flush remainder of an oversized line in bounded chunks.
                                slice = &slice[take..];
                            } else {
                                slice = &slice[nl_pos + 1..];
                            }
                        } else {
                            let room =
                                MAX_SUPERVISOR_LOG_LINE_BYTES.saturating_sub(line_buf.len());
                            if room == 0 {
                                emit_prefixed_line(label, &line_buf, is_stderr);
                                line_buf.clear();
                                continue;
                            }
                            let take = slice.len().min(room);
                            line_buf.extend_from_slice(&slice[..take]);
                            slice = &slice[take..];
                            if line_buf.len() >= MAX_SUPERVISOR_LOG_LINE_BYTES {
                                emit_prefixed_line(label, &line_buf, is_stderr);
                                line_buf.clear();
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
    })
}

/// Places a child command in its own Unix process group so `SIGTERM` / `SIGKILL` reaches its
/// entire process tree (including shell wrappers like `npm run dev` -> `vp dev`).
pub fn configure_child_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// Waits for either `SIGINT` (Ctrl+C) or Unix `SIGTERM`.
pub async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => res,
            _ = sigterm.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

#[cfg(unix)]
fn signal_child_process_group(child: &Child, sig: i32) {
    let Some(pid) = child.id() else {
        return;
    };
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    // Strictly require PGID > 1 so `-pgid` can never target 0 (self group) or -1 (all procs).
    if pgid <= 1 {
        return;
    }
    // SAFETY: `kill(-pgid, sig)` signals the dedicated process group created via `process_group(0)`.
    unsafe {
        let _ = libc::kill(-pgid, sig);
    }
}

/// Gracefully terminates `child` (sending Unix `SIGTERM` to its dedicated process group first,
/// waiting up to `grace`, then escalating to `SIGKILL` and reaping without redundant waits).
pub async fn shutdown_child(child: &mut Child, grace: Duration) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }

    #[cfg(unix)]
    {
        signal_child_process_group(child, libc::SIGTERM);

        if matches!(tokio::time::timeout(grace, child.wait()).await, Ok(Ok(_))) {
            return;
        }

        signal_child_process_group(child, libc::SIGKILL);
        // `Child::kill()` in Tokio sends `SIGKILL` AND awaits `wait()` to reap the child.
        let _ = child.kill().await;
    }

    #[cfg(not(unix))]
    {
        let _ = grace;
        let _ = child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn restart_policy_backoff_doubles_and_caps_at_max() {
        let policy = RestartPolicy::daemon();
        assert_eq!(policy.backoff_for_attempt(0), Duration::from_secs(1));
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_secs(2));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_secs(4));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_secs(8));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_secs(16));
        assert_eq!(policy.backoff_for_attempt(5), Duration::from_secs(30));
        assert_eq!(policy.backoff_for_attempt(20), Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_restarts_crashed_child_with_backoff_and_recovers() {
        let dir = TempDir::new().expect("temp dir");
        let counter_file = dir.path().join("runs.txt");
        let script = format!(
            "echo x >> '{path}'; count=$(wc -l < '{path}'); if [ \"$count\" -lt 2 ]; then exit 1; fi; trap 'exit 0' TERM; sleep 30 & wait $!",
            path = counter_file.display()
        );

        let mut supervisor = ChildSupervisor::new(Duration::from_secs(2));
        supervisor.spawn(SupervisedChildSpec {
            label: "test-worker",
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), script],
            cwd: None,
            env: Vec::new(),
            log_mode: ChildLogMode::Prefixed("test-worker"),
            restart: RestartPolicy {
                enabled: true,
                initial_backoff: Duration::from_millis(40),
                max_backoff: Duration::from_millis(200),
                rapid_crash_window: Duration::from_secs(3),
                max_rapid_crashes: 5,
            },
        });

        // Wait until the child has started a 2nd time and stayed alive.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let count = fs::read_to_string(&counter_file)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            if count >= 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected supervisor to restart crashed child at least once"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let stop_started = Instant::now();
        let outcomes = supervisor.shutdown().await;
        assert_eq!(outcomes, vec![("test-worker", SupervisorStopReason::Shutdown)]);
        assert!(
            stop_started.elapsed() < Duration::from_millis(1500),
            "SIGTERM shutdown should complete promptly before SIGKILL fallback"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_rapid_crash_circuit_breaker_stops_hot_looping() {
        let dir = TempDir::new().expect("temp dir");
        let counter_file = dir.path().join("crashes.txt");
        let script = format!("echo crash >> '{}'; exit 42", counter_file.display());

        let mut supervisor = ChildSupervisor::new(Duration::from_secs(1));
        supervisor.spawn(SupervisedChildSpec {
            label: "flaky-worker",
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), script],
            cwd: None,
            env: Vec::new(),
            log_mode: ChildLogMode::Prefixed("flaky-worker"),
            restart: RestartPolicy {
                enabled: true,
                initial_backoff: Duration::from_millis(10),
                max_backoff: Duration::from_millis(30),
                rapid_crash_window: Duration::from_secs(3),
                max_rapid_crashes: 3,
            },
        });

        // Give the rapid-crash loop time to hit the 3-crash circuit breaker.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let count = fs::read_to_string(&counter_file)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            if count >= 3 {
                tokio::time::sleep(Duration::from_millis(80)).await;
                break;
            }
            assert!(Instant::now() < deadline, "expected 3 rapid crashes");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let outcomes = supervisor.shutdown().await;
        assert_eq!(
            outcomes,
            vec![("flaky-worker", SupervisorStopReason::CircuitBroken { rapid_crashes: 3 })]
        );
        let total_runs = fs::read_to_string(&counter_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(total_runs, 3, "circuit breaker must stop after exactly max_rapid_crashes");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_child_sends_sigterm_to_process_group_promptly() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "trap 'exit 0' TERM; sleep 30 & wait $!"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        configure_child_process_group(&mut cmd);
        let mut child = cmd.spawn().expect("spawn test shell");

        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = Instant::now();
        shutdown_child(&mut child, Duration::from_secs(2)).await;
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "shutdown_child should terminate via SIGTERM before the 2s SIGKILL fallback"
        );
    }
}
