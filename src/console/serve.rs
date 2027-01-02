//! Stoke `serve` console command wrapping `Application::into_router()` with outer HTTP layers
//! (canonical trailing-slash 301 redirects) while preserving `laravel-rust`'s server flags,
//! `max_connections` concurrency limit, TCP_NODELAY, bounded `shutdown_timeout` draining, and
//! optional single-container supervised worker + scheduler processes (`T12.9`).

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use laravel::axum::serve::{Listener, ListenerExt as _};
use laravel::config::logging::LogFormat;
use laravel::console::{Console, clap};
use laravel::foundation::Application;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::console::supervisor::{
    ChildLogMode, ChildSupervisor, RestartPolicy, SupervisedChildSpec, SupervisorStopReason,
    wait_for_fatal_exit, wait_for_shutdown_signal,
};
use crate::console::update_check::NO_UPDATE_NOTIFIER_ENV;
use crate::http::middleware::trailing_slash::wrap_public_router_with_config;
use crate::state::AppState;

/// Default queue list drained by `stoke serve --worker`.
pub const DEFAULT_WORKER_QUEUES: &str = "default,workflows,webhooks,mail,ai,git";

/// Environment variable enabling the embedded queue worker (`true` | `1`).
pub const ENV_EMBEDDED_WORKER: &str = "STOKE_EMBEDDED_WORKER";

/// Environment variable overriding the comma-separated worker queues.
pub const ENV_WORKER_QUEUES: &str = "STOKE_WORKER_QUEUES";

/// Environment variable explicitly enabling or disabling the embedded scheduler (`true`/`1`/`false`/`0`).
pub const ENV_EMBEDDED_SCHEDULER: &str = "STOKE_EMBEDDED_SCHEDULER";

/// Serve the application.
#[derive(Debug, Clone, clap::Parser)]
#[command(name = "serve", about = "Serve the application")]
pub struct ServeCommand {
    /// The address to listen on, instead of the server configuration's.
    #[arg(long, value_name = "ADDRESS")]
    pub host: Option<String>,
    /// The port to listen on, instead of the server configuration's.
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// Supervise an embedded `stoke queue:work` worker (and scheduler by default) in this container.
    #[arg(long)]
    pub worker: bool,
    /// Comma-separated queue names passed to the embedded `queue:work` process.
    #[arg(long, value_name = "LIST")]
    pub worker_queues: Option<String>,
    /// Supervise an embedded `stoke schedule:work` scheduler process (defaults to true with `--worker`).
    #[arg(long, conflicts_with = "no_scheduler")]
    pub scheduler: bool,
    /// Disable the embedded `stoke schedule:work` scheduler when `--worker` is active.
    #[arg(long, conflicts_with = "scheduler")]
    pub no_scheduler: bool,
}

/// Resolved embedded worker & scheduler supervision plan derived from CLI flags, env vars, and
/// active `QUEUE_CONNECTION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedWorkerPlan {
    /// Whether `--worker` or `STOKE_EMBEDDED_WORKER=true|1` was requested.
    pub worker_requested: bool,
    /// Whether `queue:work` should actually be spawned (`false` when `QUEUE_CONNECTION` is `sync`/`discard`).
    pub spawn_queue_worker: bool,
    /// Reason `queue:work` was skipped (e.g. `"sync"` or `"discard"`), when applicable.
    pub skipped_queue_connection: Option<String>,
    /// Comma-separated queue list for `queue:work --queue=...`.
    pub worker_queues: String,
    /// Whether `schedule:work` should be spawned.
    pub spawn_scheduler: bool,
}

impl EmbeddedWorkerPlan {
    /// Builds the child specifications to spawn under [`ChildSupervisor`], always applying the
    /// non-recursion and update-notifier suppression environment guards.
    #[must_use]
    pub fn build_child_specs(
        &self,
        current_exe: &Path,
        cwd: Option<PathBuf>,
    ) -> Vec<SupervisedChildSpec> {
        self.build_child_specs_with_log_mode(current_exe, cwd, false)
    }

    /// Builds child specifications, inheriting raw stdout/stderr without `[label] ` prefixes when
    /// `inherit_logs` is `true` (e.g. `LOG_FORMAT=json` structured NDJSON logging).
    #[must_use]
    pub fn build_child_specs_with_log_mode(
        &self,
        current_exe: &Path,
        cwd: Option<PathBuf>,
        inherit_logs: bool,
    ) -> Vec<SupervisedChildSpec> {
        let mut specs = Vec::new();
        let child_env = vec![
            (NO_UPDATE_NOTIFIER_ENV.to_owned(), "1".to_owned()),
            (ENV_EMBEDDED_WORKER.to_owned(), "0".to_owned()),
            (ENV_EMBEDDED_SCHEDULER.to_owned(), "0".to_owned()),
        ];

        if self.spawn_queue_worker {
            specs.push(SupervisedChildSpec {
                label: "worker",
                program: current_exe.to_path_buf(),
                args: vec![
                    "queue:work".to_owned(),
                    format!("--queue={}", self.worker_queues),
                ],
                cwd: cwd.clone(),
                env: child_env.clone(),
                log_mode: if inherit_logs {
                    ChildLogMode::Inherit
                } else {
                    ChildLogMode::Prefixed("worker")
                },
                restart: RestartPolicy::daemon(),
            });
        }

        if self.spawn_scheduler {
            specs.push(SupervisedChildSpec {
                label: "scheduler",
                program: current_exe.to_path_buf(),
                args: vec!["schedule:work".to_owned()],
                cwd,
                env: child_env,
                log_mode: if inherit_logs {
                    ChildLogMode::Inherit
                } else {
                    ChildLogMode::Prefixed("scheduler")
                },
                restart: RestartPolicy::daemon(),
            });
        }

        specs
    }
}

impl ServeCommand {
    /// Resolves embedded worker and scheduler settings from CLI flags + `env_lookup` + active
    /// `queue_connection` name.
    #[must_use]
    pub fn resolve_worker_plan<F>(
        &self,
        env_lookup: F,
        queue_connection: &str,
    ) -> EmbeddedWorkerPlan
    where
        F: Fn(&str) -> Option<String>,
    {
        let worker_requested = self.worker
            || env_lookup(ENV_EMBEDDED_WORKER)
                .as_deref()
                .and_then(parse_env_bool)
                .unwrap_or(false);

        let raw_queues = self
            .worker_queues
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                env_lookup(ENV_WORKER_QUEUES)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            });
        let worker_queues = raw_queues
            .as_deref()
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|q| !q.is_empty())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_WORKER_QUEUES.to_owned());

        let spawn_scheduler = if self.scheduler {
            true
        } else if self.no_scheduler {
            false
        } else if let Some(explicit) = env_lookup(ENV_EMBEDDED_SCHEDULER)
            .as_deref()
            .and_then(parse_env_bool)
        {
            explicit
        } else {
            worker_requested
        };

        let normalized_conn = queue_connection.trim().to_ascii_lowercase();
        let is_non_worker_connection = matches!(normalized_conn.as_str(), "sync" | "discard");
        let spawn_queue_worker = worker_requested && !is_non_worker_connection;
        let skipped_queue_connection =
            (worker_requested && is_non_worker_connection).then_some(normalized_conn);

        EmbeddedWorkerPlan {
            worker_requested,
            spawn_queue_worker,
            skipped_queue_connection,
            worker_queues,
            spawn_scheduler,
        }
    }
}

pub(crate) fn parse_env_bool(raw: &str) -> Option<bool> {
    let unquoted = raw.trim().trim_matches('"').trim_matches('\'').trim();
    match unquoted.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Connection-capped listener mirroring `laravel-rust`'s `LimitedListener`, keeping excess
/// connections in the kernel accept queue until an in-flight connection closes.
struct LimitedListener {
    listener: TcpListener,
    open: Option<Arc<Semaphore>>,
}

impl LimitedListener {
    fn new(listener: TcpListener, max_connections: usize) -> Self {
        Self {
            listener,
            open: (max_connections > 0)
                .then(|| Arc::new(Semaphore::new(max_connections.min(Semaphore::MAX_PERMITS)))),
        }
    }
}

struct LimitedStream {
    stream: TcpStream,
    _permit: Option<OwnedSemaphorePermit>,
}

impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Listener for LimitedListener {
    type Io = LimitedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let permit = match &self.open {
            Some(open) => Arc::clone(open).acquire_owned().await.ok(),
            None => None,
        };
        let (stream, addr) = Listener::accept(&mut self.listener).await;
        let _ = stream.set_nodelay(true);
        (
            LimitedStream {
                stream,
                _permit: permit,
            },
            addr,
        )
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

#[laravel::console::command(long_running)]
impl ServeCommand {
    async fn handle(self, app: &Application, console: &mut Console) -> laravel::Result<u8> {
        let server_cfg = &app.config().server;
        let host = self.host.clone().unwrap_or_else(|| server_cfg.host.clone());
        let port = self.port.unwrap_or(server_cfg.port);
        let max_connections = server_cfg.max_connections;
        let grace = server_cfg.shutdown_timeout;
        let queue_connection = app.config().queue.default.clone();
        let worker_plan = self.resolve_worker_plan(|k| std::env::var(k).ok(), &queue_connection);

        app.boot().await?;
        let state_inject = app.resolve::<AppState>().await;
        let state: Arc<AppState> = Arc::new((*state_inject).clone());

        if worker_plan.spawn_queue_worker
            && state.content_store.config().git.queue.in_process_fallback
        {
            tracing::warn!(
                target: "stoke::serve",
                "`git.queue.in_process_fallback` is deprecated when running `stoke serve --worker`; embedded workers drain all queues (`{}`)",
                worker_plan.worker_queues
            );
            console.warn(
                "`git.queue.in_process_fallback` is soft-deprecated when using `stoke serve --worker` (which drains all queues including `git`). You can set `git.queue.in_process_fallback: false` in `config/stoke.yaml`.",
            );
        }

        let router = wrap_public_router_with_config(
            app.clone().into_router(),
            Arc::clone(&state),
            app.config(),
        );

        let tcp_listener = TcpListener::bind((host.as_str(), port))
            .await
            .map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("failed to serve on `{host}:{port}`: {err}"),
                )
            })?;
        let address = tcp_listener.local_addr()?;
        console.info(format!(
            "Server running at `http://{address}`. Press Ctrl+C to stop."
        ));

        if let Some(ref skipped_conn) = worker_plan.skipped_queue_connection {
            tracing::info!(
                target: "stoke::serve",
                queue_connection = %skipped_conn,
                "skipping embedded `queue:work` child because QUEUE_CONNECTION is non-worker"
            );
            console.warn(format!(
                "Skipping embedded `queue:work` because `QUEUE_CONNECTION={skipped_conn}` executes jobs inline or discards them."
            ));
        }

        let mut supervisor: Option<ChildSupervisor> = None;
        if worker_plan.spawn_queue_worker || worker_plan.spawn_scheduler {
            let current_exe = std::env::current_exe().map_err(|err| {
                io::Error::other(format!("failed to locate current stoke executable: {err}"))
            })?;
            let inherit_logs = app.config().logging.format == LogFormat::Json
                || app
                    .config()
                    .logging
                    .channels
                    .iter()
                    .any(|ch| ch.format == Some(LogFormat::Json));
            let specs = worker_plan.build_child_specs_with_log_mode(
                &current_exe,
                Some(state.root().to_path_buf()),
                inherit_logs,
            );
            // Reserve 2s inside `server.shutdown_timeout` for SIGKILL + reap so `shutdown_within`
            // never aborts supervision tasks before process-group escalation completes.
            let child_grace = if *grace > Duration::from_secs(3) {
                (*grace).saturating_sub(Duration::from_secs(2))
            } else {
                *grace / 2
            };
            let mut sup = ChildSupervisor::new(child_grace);
            for spec in specs {
                if spec.label == "worker" {
                    console.info(format!(
                        "Supervising embedded queue worker (`stoke queue:work --queue={}`).",
                        worker_plan.worker_queues
                    ));
                } else if spec.label == "scheduler" {
                    console.info("Supervising embedded scheduler (`stoke schedule:work`).");
                }
                sup.spawn(spec);
            }
            supervisor = Some(sup);
        }

        // `tap_io` wraps `LimitedListener` in Axum's `TapIo`, which provides the blanket
        // `Connected<IncomingStream<'_, TapIo<L, _>>> for SocketAddr` impl required by
        // `into_make_service_with_connect_info::<SocketAddr>()`.
        let listener = LimitedListener::new(tcp_listener, max_connections).tap_io(|_| {});
        let (stopping_tx, stopping_rx) = tokio::sync::oneshot::channel::<()>();
        let shutdown_trigger = supervisor.as_ref().map(ChildSupervisor::shutdown_handle);
        let mut fatal_rx = supervisor.as_ref().map(ChildSupervisor::fatal_exit_receiver);
        let fatal_child_exit = Arc::new(std::sync::Mutex::new(
            None::<(&'static str, SupervisorStopReason)>,
        ));
        let fatal_child_exit_signal = Arc::clone(&fatal_child_exit);
        let shutdown_started = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let shutdown_started_signal = Arc::clone(&shutdown_started);

        let server = laravel::axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let fatal_wait = async {
                if let Some(ref mut rx) = fatal_rx {
                    wait_for_fatal_exit(rx).await
                } else {
                    std::future::pending().await
                }
            };
            tokio::select! {
                _ = wait_for_shutdown_signal() => {}
                fatal = fatal_wait => {
                    tracing::error!(
                        target: "stoke::serve",
                        label = fatal.0,
                        reason = ?fatal.1,
                        "embedded supervised child exited fatally; initiating graceful server shutdown so platform can restart the container"
                    );
                    if let Ok(mut guard) = fatal_child_exit_signal.lock() {
                        *guard = Some(fatal);
                    }
                }
            }
            if let Ok(mut guard) = shutdown_started_signal.lock() {
                *guard = Some(Instant::now());
            }
            // Signal supervised worker & scheduler concurrently with HTTP draining so both share
            // the same `server.shutdown_timeout` budget (e.g. Kubernetes / Laravel Cloud 30s SIGTERM).
            if let Some(ref tx) = shutdown_trigger {
                let _ = tx.send(true);
            }
            let _ = stopping_tx.send(());
        });

        let deadline = async {
            if stopping_rx.await.is_ok() {
                console.info(format!(
                    "Stopping. Waiting up to {grace} for in-flight requests and embedded workers to finish."
                ));
                tokio::time::sleep(*grace).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        let server_outcome = tokio::select! {
            result = server => {
                Some(result)
            }
            () = deadline => {
                None
            }
        };
        if server_outcome.is_none() {
            console.warn(format!(
                "Stopped with connections still open after {grace}."
            ));
        }

        // Ensure supervised children always tear down cleanly within the remaining grace budget,
        // leaving at least a 2s window for SIGKILL escalation and process reaping.
        let mut supervised_fatal = fatal_child_exit.lock().ok().and_then(|g| *g);
        if let Some(sup) = supervisor {
            let remaining = shutdown_started
                .lock()
                .ok()
                .and_then(|g| *g)
                .map_or(*grace, |t| (*grace).saturating_sub(t.elapsed()))
                .max(Duration::from_secs(2));
            let outcomes = sup.shutdown_within(Some(remaining)).await;
            if supervised_fatal.is_none() {
                supervised_fatal = outcomes.into_iter().find(|(_, reason)| {
                    matches!(
                        reason,
                        SupervisorStopReason::CircuitBroken { .. }
                            | SupervisorStopReason::SpawnFailed
                    )
                });
            }
        }

        if let Some(result) = server_outcome {
            result?;
        }

        if let Some((label, reason)) = supervised_fatal {
            console.error(format!(
                "Embedded supervised process `{label}` terminated fatally ({reason:?}); exiting with status 1."
            ));
            return Ok(1);
        }

        Ok(0)
    }
}
