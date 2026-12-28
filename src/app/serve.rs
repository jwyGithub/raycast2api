//! HTTP 监听、服务运行和优雅停机。

use raycast2api::config::Settings;
use raycast2api::server::{build_router, state::SharedState};
use tokio::net::TcpListener;

pub(super) async fn bind(settings: &Settings) -> Result<TcpListener, String> {
    TcpListener::bind(settings.bind_addr)
        .await
        .map_err(|err| format!("failed to bind {}: {err}", settings.bind_addr))
}

pub(super) async fn run(listener: TcpListener, state: SharedState) -> Result<(), String> {
    let app = build_router(state);
    if let Ok(address) = listener.local_addr() {
        raycast2api::trace_info!(
            "startup",
            "raycast2api gateway listening on http://{}",
            address
        );
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|err| format!("server error: {err}"))
}

/// Resolve once Ctrl-C (or SIGTERM on Unix) is received, enabling graceful shutdown.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    raycast2api::trace_info!("startup", "shutdown signal received");
}
