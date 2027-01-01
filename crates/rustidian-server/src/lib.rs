//! Rustidian server library: HTTP `/v1/*`, Discovery/OAuth 2.1, 24-event SSE broker,
//! `rustidian.collab.v1` WebSocket CRDT engine, persistent `redb` catalog, and Stage 4b MCP hooks.

pub mod auth;
pub mod collab;
pub mod config;
pub mod error;
pub mod events;
pub mod locks;
pub mod mcp;
pub mod presence;
pub mod routes;
pub mod state;
pub mod store;
pub mod vault_engine;

pub use config::ServerConfig;
pub use error::{ApiError, ApiResult, ServerError};
pub use routes::{build_router, build_router_with_mcp};
pub use state::AppState;

use axum::Router;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::net::TcpListener;

/// Running test server handle bound to `127.0.0.1:<ephemeral>` or a Unix domain socket.
pub struct TestServerHandle {
    pub state: Arc<AppState>,
    pub base_url: String,
    pub listen_addr: Option<SocketAddr>,
    pub unix_socket: Option<PathBuf>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl TestServerHandle {
    /// Gracefully shuts down the test server, flushing all dirty collaborative rooms first.
    pub async fn shutdown(mut self) {
        self.state.collab.flush_all().await;
        let _ = self.state.shutdown_tx.send(());
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
        if let Some(sock) = &self.unix_socket {
            let _ = std::fs::remove_file(sock);
        }
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(sock) = &self.unix_socket {
            let _ = std::fs::remove_file(sock);
        }
    }
}

/// Spawns a live server instance in the background for end-to-end integration testing.
///
/// Supports both loopback TCP (`listen_addr = 127.0.0.1:0`) and Unix domain socket (`unix_socket = Some(...)`).
pub async fn spawn_test_server(config: ServerConfig) -> Result<TestServerHandle, ServerError> {
    spawn_test_server_with_mcp(config, Some(crate::mcp::http::router())).await
}

/// Spawns a live test server with an optional Stage 4b MCP router mounted.
pub async fn spawn_test_server_with_mcp(
    mut config: ServerConfig,
    mcp_router: Option<Router<Arc<AppState>>>,
) -> Result<TestServerHandle, ServerError> {
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    #[cfg(unix)]
    if let Some(sock_path) = config.unix_socket.clone() {
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }
        let listener = tokio::net::UnixListener::bind(&sock_path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        }
        let state = AppState::initialize(config)?;
        let app = build_router_with_mcp(Arc::clone(&state), mcp_router);
        let state_for_shutdown = Arc::clone(&state);
        let jh = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                    state_for_shutdown.collab.flush_all().await;
                })
                .await;
        });
        let base_url = format!("unix://{}", sock_path.display());
        return Ok(TestServerHandle {
            state,
            base_url,
            listen_addr: None,
            unix_socket: Some(sock_path),
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(jh),
        });
    }

    let listener = TcpListener::bind(config.listen_addr).await?;
    let bound_addr = listener.local_addr()?;
    config.listen_addr = bound_addr;
    let base_url = if let Some(ref pub_url) = config.public_base_url {
        pub_url.trim_end_matches('/').to_owned()
    } else {
        let u = format!("http://{bound_addr}");
        config.public_base_url = Some(u.clone());
        u
    };

    let state = AppState::initialize(config)?;
    let app = build_router_with_mcp(Arc::clone(&state), mcp_router);
    let state_for_shutdown = Arc::clone(&state);

    let jh = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
                state_for_shutdown.collab.flush_all().await;
            })
            .await;
    });

    Ok(TestServerHandle {
        state,
        base_url,
        listen_addr: Some(bound_addr),
        unix_socket: None,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(jh),
    })
}

/// Runs `rustidian-server` until `SIGINT` / `SIGTERM`, flushing all dirty collaborative rooms
/// atomically before exit.
pub async fn serve(config: ServerConfig) -> Result<(), ServerError> {
    serve_with_mcp(config, Some(crate::mcp::http::router())).await
}

/// Runs `rustidian-server` with an optional Stage 4b MCP sub-router mounted on `/mcp`.
pub async fn serve_with_mcp(
    config: ServerConfig,
    mcp_router: Option<Router<Arc<AppState>>>,
) -> Result<(), ServerError> {
    let state = AppState::initialize(config.clone())?;
    let app = build_router_with_mcp(Arc::clone(&state), mcp_router);

    #[cfg(unix)]
    if let Some(sock_path) = config.unix_socket.clone() {
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }
        let listener = tokio::net::UnixListener::bind(&sock_path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
        }
        eprintln!(
            "rustidian-server listening on unix://{} (auth_mode={:?})",
            sock_path.display(),
            config.auth_mode
        );
        let state_shutdown = Arc::clone(&state);
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                wait_for_shutdown_signal().await;
                state_shutdown.collab.flush_all().await;
                let _ = state_shutdown.shutdown_tx.send(());
            })
            .await
            .map_err(|e| ServerError(e.to_string()))?;
        let _ = std::fs::remove_file(&sock_path);
        return Ok(());
    }

    let listener = TcpListener::bind(config.listen_addr).await?;
    let bound = listener.local_addr()?;
    eprintln!(
        "rustidian-server listening on http://{bound} (auth_mode={:?})",
        config.auth_mode
    );
    let state_shutdown = Arc::clone(&state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            wait_for_shutdown_signal().await;
            state_shutdown.collab.flush_all().await;
        })
        .await
        .map_err(|e| ServerError(e.to_string()))?;
    Ok(())
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
