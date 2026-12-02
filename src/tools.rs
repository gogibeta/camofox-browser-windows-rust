//! Unified 35-tool contract (all 31 upstream camofox-browser tools + `camofox_set_mode`,
//! `camofox_shutdown`, `camofox_prewarm`, and `camofox_diagnostics`).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::config::BrowserMode;
use crate::engine::BrowserEngine;

pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool("camofox_create_tab", "Open a new browser tab inside the current window (or set newWindow=true). Supports headless or headed mode.", json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "userId": { "type": "string" },
                "sessionKey": { "type": "string" },
                "headless": { "type": "boolean" },
                "newWindow": { "type": "boolean", "description": "Set true to force a separate top-level window instead of a tab" }
            },
            "required": ["url"]
        })),
        tool("camofox_set_mode", "Switch Windows browser between headless (silent) and headed (visible window) while preserving cookies/storage", json!({
            "type": "object",
            "properties": {
                "mode": { "type": "string", "enum": ["headless", "headed"] },
                "userId": { "type": "string" }
            },
            "required": ["mode"]
        })),
        tool("camofox_shutdown", "Cleanly shut down the running Camoufox browser process tree and clear stale locks", json!({
            "type": "object",
            "properties": {}
        })),
        tool("camofox_prewarm", "Pre-launch Camoufox in headless or headed mode to eliminate cold first-tab latency", json!({
            "type": "object",
            "properties": {
                "userId": { "type": "string" },
                "headless": { "type": "boolean" }
            }
        })),
        tool("camofox_diagnostics", "Auto log debugger: return structured diagnostics, recent error logs, stale lock checks, and auto-diagnosis hints", json!({
            "type": "object",
            "properties": {
                "tail": { "type": "integer", "description": "Number of recent log events to include (default 50)" }
            }
        })),
        tool("camofox_snapshot", "Get compact accessibility snapshot with stable eN element refs (supports maxChars & lang)", json!({
            "type": "object",
            "properties": {
                "tabId": { "type": "string" },
                "maxChars": { "type": "integer" },
                "lang": { "type": "string" }
            },
            "required": ["tabId"]
        })),
        tool("camofox_actionables", "List clickable and fillable elements with eN refs", tab_schema(&[])),
        tool("camofox_ax", "Get raw accessibility snapshot of a tab", tab_schema(&[])),
        tool("camofox_click", "Click an element by eN ref or CSS selector", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "ref": { "type": "string" }, "selector": { "type": "string" } },
            "required": ["tabId"]
        })),
        tool("camofox_type", "Type text into an element by ref or selector", json!({
            "type": "object",
            "properties": {
                "tabId": { "type": "string" }, "text": { "type": "string" },
                "ref": { "type": "string" }, "selector": { "type": "string" }, "pressEnter": { "type": "boolean" }
            },
            "required": ["tabId", "text"]
        })),
        tool("camofox_press", "Press a keyboard key (Enter, Escape, Tab, ArrowDown, etc.)", tab_schema(&["key"])),
        tool("camofox_select", "Select an option in a native <select> element", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "ref": { "type": "string" }, "selector": { "type": "string" }, "value": { "type": "string" } },
            "required": ["tabId", "value"]
        })),
        tool("camofox_navigate", "Navigate an existing tab to a URL or @macro", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "url": { "type": "string" }, "macro": { "type": "string" }, "query": { "type": "string" } },
            "required": ["tabId"]
        })),
        tool("camofox_scroll", "Scroll page up/down/left/right", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "direction": { "type": "string" }, "amount": { "type": "number" } },
            "required": ["tabId"]
        })),
        tool("camofox_mouse_wheel", "Send a mouse wheel event at coordinates", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "x": { "type": "number" }, "y": { "type": "number" }, "deltaX": { "type": "number" }, "deltaY": { "type": "number" } },
            "required": ["tabId"]
        })),
        tool("camofox_drag", "Perform a mouse drag between two coordinates", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "fromX": { "type": "number" }, "fromY": { "type": "number" }, "toX": { "type": "number" }, "toY": { "type": "number" } },
            "required": ["tabId", "fromX", "fromY", "toX", "toY"]
        })),
        tool("camofox_screenshot", "Capture a PNG screenshot of a tab", tab_schema(&[])),
        tool("camofox_close_tab", "Close a browser tab", tab_schema(&[])),
        tool("camofox_list_tabs", "List open browser tabs", json!({ "type": "object", "properties": { "userId": { "type": "string" } } })),
        tool("camofox_activate", "Focus/activate a browser tab", tab_schema(&[])),
        tool("camofox_back", "Navigate back in tab history", tab_schema(&[])),
        tool("camofox_forward", "Navigate forward in tab history", tab_schema(&[])),
        tool("camofox_refresh", "Reload the current page", tab_schema(&[])),
        tool("camofox_viewport", "Set the tab viewport width and height", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "width": { "type": "integer" }, "height": { "type": "integer" } },
            "required": ["tabId", "width", "height"]
        })),
        tool("camofox_wait", "Wait for page settle", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "timeoutMs": { "type": "integer" } },
            "required": ["tabId"]
        })),
        tool("camofox_evaluate", "Evaluate JavaScript in a tab context", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "expression": { "type": "string" }, "timeoutMs": { "type": "integer" } },
            "required": ["tabId", "expression"]
        })),
        tool("camofox_init_script", "Register a script to run before future navigations", tab_schema(&["script"])),
        tool("camofox_extract", "Extract structured page content", tab_schema(&[])),
        tool("camofox_links", "List links on the page", tab_schema(&[])),
        tool("camofox_images", "List images on the page", tab_schema(&[])),
        tool("camofox_table_rows", "Read rows from a table on the page", tab_schema(&[])),
        tool("camofox_upload", "Attach files from the uploads directory to a file input", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "files": { "type": "array", "items": { "type": "string" } } },
            "required": ["tabId", "files"]
        })),
        tool("camofox_export_storage_state", "Export cookies and storage state for a session", tab_schema(&[])),
        tool("camofox_import_cookies", "Import cookies JSON array into a session (normalizes expires & verifies jar)", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "userId": { "type": "string" }, "cookies": { "type": "array" } },
            "required": ["tabId", "cookies"]
        })),
        tool("camofox_import_local_storage", "Seed localStorage entries for an origin", json!({
            "type": "object",
            "properties": { "tabId": { "type": "string" }, "origin": { "type": "string" }, "entries": { "type": "object" } },
            "required": ["tabId", "origin", "entries"]
        })),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}

fn tab_schema(extra_required: &[&str]) -> Value {
    let mut props = serde_json::Map::new();
    props.insert("tabId".to_string(), json!({ "type": "string" }));
    let mut req = vec![json!("tabId")];
    for k in extra_required {
        props.insert((*k).to_string(), json!({ "type": "string" }));
        req.push(json!(k));
    }
    json!({ "type": "object", "properties": props, "required": req })
}

pub async fn dispatch_tool(
    engine: &BrowserEngine,
    name: &str,
    args: &Value,
    default_user_id: &str,
) -> Result<Value> {
    let res = dispatch_tool_inner(engine, name, args, default_user_id).await;
    if let Err(ref e) = res {
        engine.diagnostics.error(
            "tool",
            &format!("Tool `{name}` failed: {e}"),
            json!({ "tool": name, "args": args }),
        );
    }
    res
}

async fn dispatch_tool_inner(
    engine: &BrowserEngine,
    name: &str,
    args: &Value,
    default_user_id: &str,
) -> Result<Value> {
    let user_id = args.get("userId").and_then(Value::as_str).unwrap_or(default_user_id);
    let session_key = args.get("sessionKey").and_then(Value::as_str).unwrap_or("default");
    let req_tab = || -> Result<&str> {
        args.get("tabId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("missing required parameter: tabId"))
    };

    match name {
        "camofox_create_tab" => {
            let url = args.get("url").and_then(Value::as_str).unwrap_or("about:blank");
            let mode = args.get("headless").and_then(Value::as_bool).map(|h| {
                if h { BrowserMode::Headless } else { BrowserMode::Headed }
            });
            let new_window = args.get("newWindow").and_then(Value::as_bool).unwrap_or(false);
            let info = engine
                .create_tab(user_id, session_key, url, mode, false, new_window)
                .await?;
            Ok(serde_json::to_value(info)?)
        }
        "camofox_set_mode" => {
            let mode_str = args.get("mode").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: mode"))?;
            let mode = match mode_str {
                "headed" => BrowserMode::Headed,
                "headless" => BrowserMode::Headless,
                other => return Err(anyhow!("invalid mode '{other}'; expected 'headless' or 'headed'")),
            };
            engine.set_mode(user_id, mode).await
        }
        "camofox_shutdown" => {
            engine.shutdown().await;
            Ok(json!({ "ok": true, "message": "Camoufox browser shut down cleanly" }))
        }
        "camofox_prewarm" => {
            let mode = args.get("headless").and_then(Value::as_bool).map(|h| {
                if h { BrowserMode::Headless } else { BrowserMode::Headed }
            });
            engine.prewarm(user_id, mode).await
        }
        "camofox_diagnostics" => {
            let tail = args.get("tail").and_then(Value::as_u64).unwrap_or(50) as usize;
            Ok(engine.diagnostics_report(tail).await)
        }
        "camofox_snapshot" | "camofox_actionables" | "camofox_ax" | "camofox_extract" => {
            let max_chars = args.get("maxChars").and_then(Value::as_u64).unwrap_or(12_000) as usize;
            let lang = args.get("lang").and_then(Value::as_str);
            engine.snapshot_with_options(req_tab()?, max_chars, lang).await
        }
        "camofox_click" => engine.click(req_tab()?, args.get("ref").and_then(Value::as_str), args.get("selector").and_then(Value::as_str)).await,
        "camofox_type" => {
            let text = args.get("text").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: text"))?;
            let press_enter = args.get("pressEnter").and_then(Value::as_bool).unwrap_or(false);
            engine.type_text(req_tab()?, text, args.get("ref").and_then(Value::as_str), args.get("selector").and_then(Value::as_str), press_enter).await
        }
        "camofox_press" => {
            let key = args.get("key").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: key"))?;
            engine.press(req_tab()?, key).await
        }
        "camofox_select" => {
            let value = args.get("value").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: value"))?;
            engine.select_option(req_tab()?, args.get("ref").and_then(Value::as_str), args.get("selector").and_then(Value::as_str), value).await
        }
        "camofox_navigate" => {
            let target = args.get("macro").and_then(Value::as_str).or_else(|| args.get("url").and_then(Value::as_str)).ok_or_else(|| anyhow!("missing required parameter: url or macro"))?;
            engine.navigate(req_tab()?, target, args.get("query").and_then(Value::as_str)).await
        }
        "camofox_scroll" => {
            let dir = args.get("direction").and_then(Value::as_str).unwrap_or("down");
            let amt = args.get("amount").and_then(Value::as_f64).unwrap_or(500.0);
            engine.scroll(req_tab()?, dir, amt).await
        }
        "camofox_mouse_wheel" => engine.mouse_wheel(
            req_tab()?,
            args.get("x").and_then(Value::as_f64).unwrap_or(400.0),
            args.get("y").and_then(Value::as_f64).unwrap_or(400.0),
            args.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0),
            args.get("deltaY").and_then(Value::as_f64).unwrap_or(300.0),
        ).await,
        "camofox_drag" => engine.drag(
            req_tab()?,
            args.get("fromX").and_then(Value::as_f64).unwrap_or(0.0),
            args.get("fromY").and_then(Value::as_f64).unwrap_or(0.0),
            args.get("toX").and_then(Value::as_f64).unwrap_or(0.0),
            args.get("toY").and_then(Value::as_f64).unwrap_or(0.0),
        ).await,
        "camofox_screenshot" => engine.screenshot(req_tab()?).await,
        "camofox_close_tab" => engine.close_tab(req_tab()?).await,
        "camofox_list_tabs" => Ok(json!({ "tabs": engine.list_tabs(args.get("userId").and_then(Value::as_str)).await })),
        "camofox_activate" => engine.activate(req_tab()?).await,
        "camofox_back" => engine.back(req_tab()?).await,
        "camofox_forward" => engine.forward(req_tab()?).await,
        "camofox_refresh" => engine.refresh(req_tab()?).await,
        "camofox_viewport" => engine.set_viewport(
            req_tab()?,
            args.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32,
            args.get("height").and_then(Value::as_u64).unwrap_or(800) as u32,
        ).await,
        "camofox_wait" => engine.wait_settle(req_tab()?, args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(1500)).await,
        "camofox_evaluate" => {
            let expr = args.get("expression").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: expression"))?;
            engine.evaluate(req_tab()?, expr, args.get("timeoutMs").and_then(Value::as_u64)).await
        }
        "camofox_init_script" => {
            let script = args.get("script").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: script"))?;
            engine.add_init_script(req_tab()?, script).await
        }
        "camofox_links" => engine.list_links(req_tab()?, args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize).await,
        "camofox_images" => engine.list_images(req_tab()?, args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize).await,
        "camofox_table_rows" => engine.table_rows(
            req_tab()?,
            args.get("tableIndex").and_then(Value::as_u64).unwrap_or(0) as usize,
            args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize,
        ).await,
        "camofox_upload" => {
            let files: Vec<String> = args.get("files").and_then(Value::as_array).map(|arr| {
                arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
            }).unwrap_or_default();
            engine.upload_files(req_tab()?, &files).await
        }
        "camofox_export_storage_state" => engine.export_storage_state(user_id, req_tab()?).await,
        "camofox_import_cookies" => {
            let cookies = args.get("cookies").and_then(Value::as_array).ok_or_else(|| anyhow!("missing required parameter: cookies"))?;
            engine.import_cookies_json(user_id, req_tab()?, cookies).await
        }
        "camofox_import_local_storage" => {
            let origin = args.get("origin").and_then(Value::as_str).ok_or_else(|| anyhow!("missing required parameter: origin"))?;
            let entries = args.get("entries").ok_or_else(|| anyhow!("missing required parameter: entries"))?;
            engine.import_local_storage(req_tab()?, origin, entries).await
        }
        other => Err(anyhow!("unknown tool: {other}")),
    }
}
