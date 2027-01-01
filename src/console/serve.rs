//! Stoke `serve` console command wrapping `Application::into_router()` with outer HTTP layers
//! (canonical trailing-slash 301 redirects) while preserving `laravel-rust`'s server flags,
//! `max_connections` concurrency limit, TCP_NODELAY, and bounded `shutdown_timeout` draining.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use laravel::axum::serve::{Listener, ListenerExt as _};
use laravel::console::{Console, clap};
use laravel::foundation::Application;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::http::middleware::trailing_slash::wrap_public_router_with_config;
use crate::state::AppState;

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
        let host = self.host.unwrap_or_else(|| server_cfg.host.clone());
        let port = self.port.unwrap_or(server_cfg.port);
        let max_connections = server_cfg.max_connections;
        let grace = server_cfg.shutdown_timeout;

        app.boot().await?;
        let state_inject = app.resolve::<AppState>().await;
        let state: Arc<AppState> = Arc::new((*state_inject).clone());
        let router = wrap_public_router_with_config(app.clone().into_router(), state, app.config());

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

        // `tap_io` wraps `LimitedListener` in Axum's `TapIo`, which provides the blanket
        // `Connected<IncomingStream<'_, TapIo<L, _>>> for SocketAddr` impl required by
        // `into_make_service_with_connect_info::<SocketAddr>()`.
        let listener = LimitedListener::new(tcp_listener, max_connections).tap_io(|_| {});
        let (stopping_tx, stopping_rx) = tokio::sync::oneshot::channel::<()>();

        let server = laravel::axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = stopping_tx.send(());
        });

        let deadline = async {
            if stopping_rx.await.is_ok() {
                console.info(format!(
                    "Stopping. Waiting up to {grace} for in-flight requests to finish."
                ));
                tokio::time::sleep(*grace).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            result = server => {
                result?;
            }
            () = deadline => {
                console.warn(format!(
                    "Stopped with connections still open after {grace}."
                ));
            }
        }

        Ok(0)
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        let ctrl_c = tokio::signal::ctrl_c();
        if let Some(ref mut sigterm) = term {
            tokio::select! {
                _ = ctrl_c => {}
                _ = sigterm.recv() => {}
            }
        } else {
            let _ = ctrl_c.await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
