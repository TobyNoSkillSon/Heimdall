#![allow(dead_code)]
//! Shared loopback HTTP/1.1 MCP request builder and socket transport for `mcp.rs` and `mcp_scoped.rs`.
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub fn endpoint_address(url: &str) -> &str {
    url.trim_start_matches("http://").trim_end_matches("/mcp")
}

pub fn build_request(address: &str, token: Option<&str>, value: &Value) -> String {
    let body = value.to_string();
    let authorization = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{authorization}\r\n{body}",
        body.len()
    )
}

pub async fn rpc_strict(url: &str, token: &str, value: Value, auth: bool) -> String {
    let address = endpoint_address(url);
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = build_request(address, auth.then_some(token), &value);
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).await.unwrap();
    reply
}

pub async fn rpc_or_refused(url: &str, token: &str, value: Value) -> String {
    let address = endpoint_address(url);
    let Ok(mut socket) = tokio::net::TcpStream::connect(address).await else { return "refused".into() };
    let request = build_request(address, Some(token), &value);
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    let _ = socket.read_to_string(&mut reply).await;
    reply
}
