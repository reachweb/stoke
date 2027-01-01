//! Shared child-process supervisor used by `stoke dev` and `stoke serve --worker` (`T12.8`).
//!
//! Provides process-group isolation on Unix, prefixed log forwarding, bounded exponential restart
//! backoff, a rapid-crash circuit breaker, and concurrent `SIGTERM` -> grace -> `SIGKILL`
//! teardown without leaking orphan children.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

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
    shutdown_grace: Duration,
    tasks: Vec<(&'static str, JoinHandle<SupervisorStopReason>)>,
}

impl ChildSupervisor {
    /// Creates a new supervisor whose children receive up to `shutdown_grace` after `SIGTERM`
    /// before escalating to `SIGKILL`.
    #[must_use]
    pub fn new(shutdown_grace: Duration) -> Self {
        let (shutdown_tx, _rx) = watch::channel(false);
        Self {
            shutdown_tx,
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
        let grace = self.shutdown_grace;
        let handle = tokio::spawn(run_supervised_child(spec, shutdown_rx, grace));
        self.tasks.push((label, handle));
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

async fn run_supervised_child(
    spec: SupervisedChildSpec,
    mut shutdown_rx: watch::Receiver<bool>,
    shutdown_grace: Duration,
) -> SupervisorStopReason {
    let mut backoff_attempt: u32 = 0;
    let mut rapid_crashes: u32 = 0;

    loop {
        if *shutdown_rx.borrow() {
            return SupervisorStopReason::Shutdown;
        }

        let mut cmd = Command::new(&spec.program);
        if let Some(ref cwd) = spec.cwd {
            cmd.current_dir(cwd);
        }
        cmd.args(&spec.args).kill_on_drop(true);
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

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                tracing::error!(
                    target: "stoke::supervisor",
                    label = spec.label,
                    program = %spec.program.display(),
                    error = %err,
                    "failed to spawn supervised child process"
                );
                if !spec.restart.enabled {
                    return SupervisorStopReason::SpawnFailed;
                }
                rapid_crashes = rapid_crashes.saturating_add(1);
                if rapid_crashes >= spec.restart.max_rapid_crashes {
                    tracing::error!(
                        target: "stoke::supervisor",
                        label = spec.label,
                        rapid_crashes,
                        "supervised child failed to spawn repeatedly; circuit breaker tripped"
                    );
                    return SupervisorStopReason::CircuitBroken { rapid_crashes };
                }
                let delay = spec.restart.backoff_for_attempt(backoff_attempt);
                backoff_attempt = backoff_attempt.saturating_add(1);
                if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                    return SupervisorStopReason::Shutdown;
                }
                continue;
            }
        };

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
            rapid_crashes = 1;
            backoff_attempt = 0;
        }

        if rapid_crashes >= spec.restart.max_rapid_crashes {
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
            return SupervisorStopReason::CircuitBroken { rapid_crashes };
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

fn spawn_stream_forwarder<R>(reader: R, label: &'static str, is_stderr: bool) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if is_stderr {
                eprintln!("[{label}] {line}");
            } else {
                println!("[{label}] {line}");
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
    // Strictly require positive PGID so `-pgid` can never target 0 (self group) or -1 (all procs).
    if pgid <= 0 {
        return;
    }
    // SAFETY: `kill(-pgid, sig)` signals the dedicated process group created via `process_group(0)`.
    unsafe {
        let _ = libc::kill(-pgid, sig);
    }
}

/// Gracefully terminates `child` (sending Unix `SIGTERM` to its dedicated process group first,
/// waiting up to `grace`, then escalating to `SIGKILL`).
pub async fn shutdown_child(child: &mut Child, grace: Duration) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }

    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGTERM);

    if tokio::time::timeout(grace, child.wait()).await.is_ok() {
        return;
    }

    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGKILL);

    let _ = child.kill().await;
    let _ = child.wait().await;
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
