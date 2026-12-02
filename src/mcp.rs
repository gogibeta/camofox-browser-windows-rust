//! Native stdio JSON-RPC 2.0 MCP server + thin HTTP proxy mode (B5) for shared engines.

use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::engine::BrowserEngine;
use crate::tools::{dispatch_tool, tool_definitions};

pub async fn run_stdio_mcp(engine: BrowserEngine) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();
    let default_user = std::env::var("CAMOFOX_USER_ID")
        .unwrap_or_else(|_| format!("mcp-{}", uuid::Uuid::new_v4()));

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_json_line(&mut stdout, &err).await?;
                continue;
            }
        };

        if let Some(resp) = handle_mcp_request(&engine, &req, &default_user).await {
            write_json_line(&mut stdout, &resp).await?;
        }
    }

    // B11: clean exit & browser shutdown as soon as MCP client closes stdin
    engine.shutdown().await;
    Ok(())
}

/// B5 fix: Thin stdio MCP proxy forwarding `tools/call` to a single shared `camofox serve` instance
/// so multiple OpenCode/Cline sessions share one browser and never race on profile locks.
pub async fn run_stdio_mcp_proxy(base_url: &str, access_key: Option<String>) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let base = base_url.trim_end_matches('/').to_string();
    let default_user = std::env::var("CAMOFOX_USER_ID").unwrap_or_else(|_| "default".to_string());

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_json_line(&mut stdout, &err).await?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        if method.starts_with("notifications/") && id.is_none() {
            continue;
        }
        let id_val = id.unwrap_or(Value::Null);

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "camofox-win-proxy",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id_val, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let mut args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                if let Some(obj) = args.as_object_mut() {
                    obj.entry("userId".to_string())
                        .or_insert_with(|| Value::String(default_user.clone()));
                }
                let url = format!("{base}/tools/{tool_name}");
                let mut http_req = client.post(&url).json(&args);
                if let Some(ref key) = access_key {
                    http_req = http_req.bearer_auth(key);
                }
                match http_req.send().await {
                    Ok(r) => {
                        let ok = r.status().is_success();
                        let text = r.text().await.unwrap_or_default();
                        json!({
                            "jsonrpc": "2.0",
                            "id": id_val,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": !ok
                            }
                        })
                    }
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": {
                            "content": [{ "type": "text", "text": format!("MCP proxy failed to reach {base}: {e}") }],
                            "isError": true
                        }
                    }),
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            }),
        };

        write_json_line(&mut stdout, &resp).await?;
    }

    Ok(())
}

pub async fn handle_mcp_request(
    engine: &BrowserEngine,
    req: &Value,
    default_user: &str,
) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");

    if method.starts_with("notifications/") && id.is_none() {
        return None;
    }

    let id_val = id.unwrap_or(Value::Null);
    let resp = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "camofox-win",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id_val, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match dispatch_tool(engine, tool_name, &args, default_user).await {
                Ok(val) => json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }],
                        "isError": false
                    }
                }),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{ "type": "text", "text": e.to_string() }],
                        "isError": true
                    }
                }),
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        }),
    };
    Some(resp)
}

async fn write_json_line(stdout: &mut tokio::io::Stdout, val: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(val)?;
    bytes.push(b'\n');
    stdout.write_all(&bytes).await?;
    stdout.flush().await?;
    Ok(())
}
