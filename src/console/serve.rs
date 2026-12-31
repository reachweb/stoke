//! Stoke `serve` console command wrapping `Application::into_router()` with outer HTTP layers
//! (canonical trailing-slash 301 redirects) while preserving `laravel-rust` flags and lifecycle.

use std::net::SocketAddr;
use std::sync::Arc;

use laravel::console::{Console, clap};
use laravel::foundation::Application;

use crate::http::middleware::trailing_slash::wrap_public_router;
use crate::state::AppState;

/// Serve the Stoke CMS application.
#[derive(Debug, Clone, clap::Parser)]
#[command(name = "serve", about = "Serve the Stoke CMS application")]
pub struct ServeCommand {
    /// The address to listen on, instead of the server configuration's.
    #[arg(long, value_name = "ADDRESS")]
    pub host: Option<String>,
    /// The port to listen on, instead of the server configuration's.
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
}

#[laravel::console::command(long_running)]
impl ServeCommand {
    async fn handle(self, app: &Application, console: &mut Console) -> laravel::Result<u8> {
        let host = self
            .host
            .unwrap_or_else(|| app.config().server.host.clone());
        let port = self.port.unwrap_or_else(|| app.config().server.port);

        app.boot().await?;
        let state_inject = app.resolve::<AppState>().await;
        let state: Arc<AppState> = Arc::new((*state_inject).clone());
        let router = wrap_public_router(app.clone().into_router(), state);

        let listener = tokio::net::TcpListener::bind((host.as_str(), port))
            .await
            .map_err(|err| {
                std::io::Error::new(
                    err.kind(),
                    format!("failed to serve on `{host}:{port}`: {err}"),
                )
            })?;
        let address = listener.local_addr()?;
        console.info(format!(
            "Server running at `http://{address}`. Press Ctrl+C to stop."
        ));

        laravel::axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal())
        .await?;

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
