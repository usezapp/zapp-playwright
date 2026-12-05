//! zapp-browser: an MCP server (JSON-RPC over stdio, one message per line) that lets a coding agent drive a local
//! Chrome and leave a Zapp report as proof. Same tools and shapes as the Node server in `src/mcp.js`, without
//! depending on Playwright's browsers.

mod auth;
mod clean;
#[cfg(test)]
mod fake;
mod locator;
mod session;
mod tools;
mod upload;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::main]
async fn main() {
    let mut mcp = tools::Mcp::default();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(message) => mcp.handle(message).await,
            Err(_) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } })),
        };
        if let Some(response) = response {
            let _ = stdout.write_all(format!("{response}\n").as_bytes()).await;
            let _ = stdout.flush().await;
        }
    }
    mcp.close().await;
}
