//! Zero-port local MCP `stdio` transport (`rustidian-server --stdio --vault <path>`)
//! built directly on the official `rmcp` SDK (`rmcp::serve_server` + `rmcp::transport::io::stdio`).
//!
//! Framing invariants (`AUTH_AND_MCP.md` §5.2):
//! - Newline-delimited UTF-8 JSON-RPC 2.0 frames over `stdin` and `stdout`.
//! - `stdout` is strictly reserved for MCP JSON-RPC 2.0 frames; all diagnostics go to `stderr`.
//! - Clean flush of any in-flight collaborative rooms and exit code `0` on `stdin` EOF.

use crate::{
    auth::AuthContext, config::ServerConfig, error::ServerError,
    mcp::dispatch::RustidianMcpHandler, state::AppState,
};
use rmcp::serve_server;
use rustidian_protocol::AuthMode;
use std::sync::Arc;

/// Runs the embedded local MCP `stdio` server until `stdin` reaches EOF.
pub async fn run(mut config: ServerConfig) -> Result<(), ServerError> {
    // Local embedded stdio always runs in single-user `AuthMode::None` with zero network sockets.
    config.auth_mode = AuthMode::None;
    config.unix_socket = None;

    let state = AppState::initialize(config)?;
    let handler = RustidianMcpHandler::new(Arc::clone(&state), AuthContext::local_synthetic());

    let running = serve_server(handler, rmcp::transport::io::stdio())
        .await
        .map_err(|e| ServerError(format!("rmcp stdio handshake failed: {e}")))?;
    let _ = running.waiting().await;

    state.collab.flush_all().await;
    let _ = state.shutdown_tx.send(());
    Ok(())
}
