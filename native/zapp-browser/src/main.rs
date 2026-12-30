//! zapp-browser: an MCP server (JSON-RPC over stdio, one message per line) that lets a coding agent drive a local
//! Chrome and leave a Zapp report as proof. Same tools and shapes as the Node server in `src/mcp.js`, without
//! depending on Playwright's browsers.

mod auth;
mod clean;
#[cfg(test)]
mod fake;
mod guide;
mod locator;
mod pace;
mod repeat;
mod report;
mod session;
mod tools;
mod upload;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Resolves when the process is asked to stop (Ctrl-C, SIGTERM, or the terminal closing).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut int), Ok(mut term), Ok(mut hup)) =
            (signal(SignalKind::interrupt()), signal(SignalKind::terminate()), signal(SignalKind::hangup()))
        else {
            return std::future::pending().await;
        };
        tokio::select! { _ = int.recv() => {}, _ = term.recv() => {}, _ = hup.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("repeat") {
        repeat::main().await;
        return;
    }
    let mut mcp = tools::Mcp::default();
    let mut input = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut shutdown = Box::pin(shutdown_signal());
    loop {
        // Reading and handling one message is a single step, so a signal stops a tool call in flight too.
        let step = async {
            let mut bytes = Vec::new();
            // Read raw bytes: a line that is not UTF-8 must not end the server.
            if input.read_until(b'\n', &mut bytes).await.ok()? == 0 {
                return None;
            }
            let line = String::from_utf8_lossy(&bytes);
            if line.trim().is_empty() {
                return Some(());
            }
            let response = match serde_json::from_str::<Value>(&line) {
                Ok(message) => mcp.handle(message).await,
                Err(_) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } })),
            };
            if let Some(response) = response {
                let _ = stdout.write_all(format!("{response}\n").as_bytes()).await;
                let _ = stdout.flush().await;
            }
            Some(())
        };
        tokio::select! {
            _ = &mut shutdown => break,
            next = step => if next.is_none() { break },
        }
    }
    // Stdin closed or a signal came in: close Chrome and ffmpeg and remove the temp profile.
    mcp.close().await;
    // Leave now: the pending stdin read runs on a thread that only ends when stdin closes, and the runtime would wait for it.
    std::process::exit(0);
}
