//! Accept requests until the process is told to stop.
//!
//! Binding the listener is the last thing that can fail at startup, and it
//! fails loudly: a port that is already in use is an error, not something to
//! run without. The IPv6 listener is the one exception — on a host with no
//! IPv6 support the gateway still serves on IPv4.

use std::net::SocketAddr;

use crate::server::build_router;
use crate::server::state::AppState;

/// Bind, serve, and return when shutdown is complete.
pub async fn serve(
    state: AppState,
    bind_addr: SocketAddr,
    bind_addr_dual: Option<SocketAddr>,
) -> Result<(), String> {
    let state = std::sync::Arc::new(state);
    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .map_err(|err| format!("failed to bind {bind_addr}: {err}"))?;
    crate::trace_info!(
        "startup",
        "raycast2api gateway listening on http://{bind_addr}"
    );
    let mut listeners = vec![listener];

    // Dual-stack: when bound to 0.0.0.0, also bind to [::]. Failing to is not fatal.
    if let Some(dual_addr) = bind_addr_dual {
        match tokio::net::TcpListener::bind(dual_addr).await {
            Ok(listener) => {
                crate::trace_info!(
                    "startup",
                    "raycast2api gateway listening on http://{dual_addr}"
                );
                listeners.push(listener);
            }
            Err(err) => {
                crate::trace_warn!("startup", "failed to bind dual-stack {dual_addr}: {err}")
            }
        }
    }

    // Said once the server is accepting requests, so that a failed bind is
    // not preceded by a line about how the running gateway is configured.
    super::warn_about_missing_configuration(&state);
    let app = build_router(state.clone());
    let mut servers = tokio::task::JoinSet::new();
    for listener in listeners {
        let app = app.clone();
        servers.spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await
        });
    }
    // After a shutdown signal every listener ends on its own and the loop
    // finishes with `Ok`. If a listener fails instead, the process is taken
    // down: `drop(servers)` below aborts the remaining listeners at once, so
    // connections they were still serving are cut without being drained.
    let outcome = loop {
        match servers.join_next().await {
            Some(Ok(Ok(()))) => continue,
            Some(Ok(Err(err))) => break Err(format!("server error: {err}")),
            Some(Err(err)) => break Err(format!("server task failed: {err}")),
            None => break Ok(()),
        }
    };
    drop(servers);
    // Requests that were still being logged when shutdown began are written
    // out here; losing them would leave the request log incomplete.
    if let Err(error) = state.log.flush() {
        crate::trace_warn!("log-store", "{}", error);
    }
    outcome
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

    crate::trace_info!("startup", "shutdown signal received");
}
