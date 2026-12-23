//! Ordered shutdown (spec 02-architecture §1).
//!
//! Every exit path (window close, the UI's close action, Ctrl+C, `--browser`
//! and `--app` modes) goes through the same order:
//!
//! 1. cancel active turns
//! 2. stop the HTTP server
//! 3. unload the engine, stop the MCP servers, the background processes and
//!    the terminals
//! 4. the UI host releases the WebView before returning
//! 5. wipe the portable runtime (in `main`, after the tokio runtime is dropped)

use crate::api::AppState;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Handle to the running HTTP server.
pub struct ServerHandle {
    pub shutdown_tx: oneshot::Sender<()>,
    pub join: JoinHandle<()>,
}

/// Steps 1–3 of the ordered shutdown. Safe to call when nothing is running.
pub async fn shutdown_services(state: &AppState, server: Option<ServerHandle>) {
    // 1. Cancel active turns (streams, pending approvals, tool subprocesses).
    state.controller.cancel_all();

    // 2. Stop the HTTP server so no new turn can start while we unload.
    if let Some(srv) = server {
        let _ = srv.shutdown_tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(2), srv.join).await;
    }

    // 3. Unload the engine, stop the MCP servers and end the background
    // processes and terminals, at the same time (graceful stop, then Job
    // Object close).
    let _ = tokio::join!(state.engine.unload(), state.mcp.stop_all(), state.processes.stop_all(), state.terminals.close_all());
}
