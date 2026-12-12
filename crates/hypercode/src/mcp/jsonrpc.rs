//! JSON-RPC transport helpers for MCP (stdio and HTTP).

use crate::mcp::config::resolve_env_value;
use serde_json::json;
use std::collections::HashMap;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The MCP `initialize` request sent on both transports. The reported
/// version comes from the crate version so it can never go stale.
fn initialize_request() -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "hypercode", "version": env!("CARGO_PKG_VERSION") }
        }
    })
}

/// Perform a JSON-RPC call over stdio transport.
pub async fn stdio_jsonrpc_session(
    command: &str,
    args: &[String],
    env: &HashMap<String, String>,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .env_clear();

    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    if let Ok(home) = std::env::var("HOME") {
        cmd.env("HOME", home);
    }

    for (k, v) in env {
        cmd.env(k, resolve_env_value(v));
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn '{}': {}", command, e))?;
    let mut stdin = child.stdin.take().ok_or("No stdin")?;
    let stdout = child.stdout.take().ok_or("No stdout")?;
    let mut reader = BufReader::new(stdout).lines();

    let init_req = initialize_request();
    stdin
        .write_all(format!("{}\n", init_req).as_bytes())
        .await
        .map_err(|e| format!("Failed to write initialize: {}", e))?;

    let _init_resp = read_response_line(&mut reader, 1).await?;

    let init_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    });
    stdin
        .write_all(format!("{}\n", init_notif).as_bytes())
        .await
        .map_err(|e| format!("Failed to write initialized: {}", e))?;

    let req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });
    stdin
        .write_all(format!("{}\n", req).as_bytes())
        .await
        .map_err(|e| format!("Failed to write request: {}", e))?;

    let resp = read_response_line(&mut reader, 2).await?;
    drop(stdin);
    let _ = child.wait().await;

    extract_result(&resp)
}

async fn read_response_line(
    reader: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: i32,
) -> Result<serde_json::Value, String> {
    loop {
        match reader.next_line().await {
            Ok(Some(line)) => {
                if line.is_empty() {
                    continue;
                }
                let val: serde_json::Value = serde_json::from_str(&line)
                    .map_err(|e| format!("Invalid JSON from server: {}", e))?;
                if val.get("id").and_then(|id| id.as_i64()) == Some(expected_id as i64) {
                    return Ok(val);
                }
            }
            Ok(None) => return Err("Server closed connection unexpectedly".to_string()),
            Err(e) => return Err(format!("Failed to read from server: {}", e)),
        }
    }
}

fn extract_result(resp: &serde_json::Value) -> Result<serde_json::Value, String> {
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown error");
        return Err(format!("JSON-RPC error: {}", msg));
    }
    resp.get("result")
        .cloned()
        .ok_or("No result in response".to_string())
}

/// Perform a JSON-RPC call over HTTP transport with MCP Streamable HTTP initialize.
pub async fn http_jsonrpc(
    http: &reqwest::Client,
    url: &str,
    headers: &HashMap<String, String>,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // Build resolved headers
    let mut resolved_headers = reqwest::header::HeaderMap::new();
    for (k, v) in headers {
        resolved_headers.insert(
            reqwest::header::HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| format!("Invalid header name '{}': {}", k, e))?,
            reqwest::header::HeaderValue::from_str(&resolve_env_value(v))
                .map_err(|e| format!("Invalid header value for '{}': {}", k, e))?,
        );
    }

    // Attempt MCP Streamable HTTP initialize
    let init_body = initialize_request();

    let mut init_req = http
        .post(url)
        .json(&init_body)
        .header("Accept", "application/json, text/event-stream");
    for (k, v) in resolved_headers.iter() {
        init_req = init_req.header(k, v);
    }

    let session_id = match init_req.send().await {
        Ok(resp) => {
            let status = resp.status();
            // Read headers before consuming the body
            let sid = if status.is_success() {
                resp.headers()
                    .get("Mcp-Session-Id")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string())
            } else {
                None
            };

            let _text = resp
                .text()
                .await
                .map_err(|e| format!("Failed to read initialize response: {}", e))?;

            if status.is_success() {
                if let Some(ref session) = sid {
                    // Send notifications/initialized with session ID
                    let notif_body = json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/initialized",
                        "params": {}
                    });
                    let mut notif_req = http
                        .post(url)
                        .json(&notif_body)
                        .header("Accept", "application/json, text/event-stream")
                        .header("Mcp-Session-Id", session);
                    for (k, v) in resolved_headers.iter() {
                        notif_req = notif_req.header(k, v);
                    }
                    let _ = notif_req.send().await;
                }

                sid
            } else {
                // Initialize failed (e.g., stateless gateway) - fall back to direct call
                None
            }
        }
        Err(_) => {
            // Initialize failed - fall back to direct call
            None
        }
    };

    // Perform the actual method call
    let body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });

    let mut req = http
        .post(url)
        .json(&body)
        .header("Accept", "application/json, text/event-stream");
    if let Some(ref sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    for (k, v) in resolved_headers.iter() {
        req = req.header(k, v);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;

    if !status.is_success() {
        return Err(format!("HTTP {} error: {}", status, text));
    }

    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid JSON response: {}", e))?;

    extract_result(&val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_initialize_request_reports_crate_version() {
        let req = initialize_request();
        assert_eq!(req["method"], "initialize");
        assert_eq!(req["params"]["clientInfo"]["name"], "hypercode");
        assert_eq!(
            req["params"]["clientInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
    }
}
