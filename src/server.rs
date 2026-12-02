//! Axum HTTP REST API + OpenClaw compatible endpoints with Bearer auth.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::BrowserMode;
use crate::engine::BrowserEngine;
use crate::macros::SUPPORTED_MACROS;
use crate::plugins::LIFECYCLE_EVENTS;
use crate::tools::{dispatch_tool, tool_definitions};

pub fn build_router(engine: BrowserEngine) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/status", get(status))
        .route("/macros", get(list_macros))
        .route("/plugins", get(list_plugins))
        .route("/tools", get(list_tools))
        .route("/tools/:name", post(call_tool))
        .route("/fast-fetch", post(fast_fetch))
        .route("/mode", post(set_mode))
        .route("/tabs", get(list_tabs).post(create_tab))
        .route("/tabs/:tab_id", delete(close_tab))
        .route("/tabs/:tab_id/navigate", post(navigate_tab))
        .route("/tabs/:tab_id/snapshot", get(snapshot_tab))
        .route("/tabs/:tab_id/click", post(click_tab))
        .route("/tabs/:tab_id/type", post(type_tab))
        .route("/tabs/:tab_id/press", post(press_tab))
        .route("/tabs/:tab_id/scroll", post(scroll_tab))
        .route("/tabs/:tab_id/screenshot", get(screenshot_tab))
        .route("/tabs/:tab_id/evaluate", post(evaluate_tab))
        .route("/youtube/transcript", post(youtube_transcript))
        .with_state(engine)
}

fn check_auth(engine: &BrowserEngine, headers: &HeaderMap) -> Result<(), Response> {
    if let Some(expected) = engine.config.access_key.as_deref() {
        let provided = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "));
        if provided != Some(expected) {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized: invalid or missing Bearer token" })),
            )
                .into_response());
        }
    }
    Ok(())
}

fn json_result(res: anyhow::Result<Value>) -> Response {
    match res {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn health(State(engine): State<BrowserEngine>) -> impl IntoResponse {
    let st = engine.status().await;
    Json(json!({
        "ok": true,
        "engine": "camoufox-rust-win",
        "mode": st.mode,
        "running": st.running
    }))
}

async fn status(State(engine): State<BrowserEngine>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    Json(engine.status().await).into_response()
}

async fn list_macros() -> impl IntoResponse {
    Json(json!({ "macros": SUPPORTED_MACROS }))
}

async fn list_plugins(State(engine): State<BrowserEngine>) -> impl IntoResponse {
    Json(json!({
        "plugins": engine.plugins.list_plugins(),
        "lifecycleEvents": LIFECYCLE_EVENTS
    }))
}

async fn list_tools() -> impl IntoResponse {
    Json(json!({ "tools": tool_definitions() }))
}

async fn call_tool(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(dispatch_tool(&engine, &name, &body, "rest-default").await)
}

#[derive(Deserialize)]
struct FastFetchReq {
    url: String,
    query: Option<String>,
}

async fn fast_fetch(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Json(req): Json<FastFetchReq>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.fast_fetch(&req.url, req.query.as_deref()).await)
}

#[derive(Deserialize)]
struct SetModeReq {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    mode: BrowserMode,
}

async fn set_mode(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Json(req): Json<SetModeReq>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let uid = req.user_id.as_deref().unwrap_or("default");
    json_result(engine.set_mode(uid, req.mode).await)
}

#[derive(Deserialize)]
struct ListTabsQuery {
    #[serde(rename = "userId")]
    user_id: Option<String>,
}

async fn list_tabs(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Query(q): Query<ListTabsQuery>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let tabs = engine.list_tabs(q.user_id.as_deref()).await;
    Json(json!({ "tabs": tabs })).into_response()
}

#[derive(Deserialize)]
struct CreateTabReq {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    #[serde(rename = "sessionKey")]
    session_key: Option<String>,
    url: Option<String>,
    headless: Option<bool>,
}

async fn create_tab(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Json(req): Json<CreateTabReq>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let mode = req.headless.map(|h| {
        if h { BrowserMode::Headless } else { BrowserMode::Headed }
    });
    let res = engine
        .create_tab(
            req.user_id.as_deref().unwrap_or("default"),
            req.session_key.as_deref().unwrap_or("default"),
            req.url.as_deref().unwrap_or("about:blank"),
            mode,
            false,
        )
        .await
        .and_then(|t| Ok(serde_json::to_value(t)?));
    json_result(res)
}

async fn close_tab(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Path(tab_id): Path<String>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.close_tab(&tab_id).await)
}

async fn navigate_tab(
    State(engine): State<BrowserEngine>,
    headers: HeaderMap,
    Path(tab_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let target = body.get("macro").and_then(Value::as_str).or_else(|| body.get("url").and_then(Value::as_str)).unwrap_or("");
    json_result(engine.navigate(&tab_id, target, body.get("query").and_then(Value::as_str)).await)
}

async fn snapshot_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.snapshot(&tab_id).await)
}

async fn click_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>, Json(body): Json<Value>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.click(&tab_id, body.get("ref").and_then(Value::as_str), body.get("selector").and_then(Value::as_str)).await)
}

async fn type_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>, Json(body): Json<Value>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    let enter = body.get("pressEnter").and_then(Value::as_bool).unwrap_or(false);
    json_result(engine.type_text(&tab_id, text, body.get("ref").and_then(Value::as_str), body.get("selector").and_then(Value::as_str), enter).await)
}

async fn press_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>, Json(body): Json<Value>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let key = body.get("key").and_then(Value::as_str).unwrap_or("Enter");
    json_result(engine.press(&tab_id, key).await)
}

async fn scroll_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>, Json(body): Json<Value>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let dir = body.get("direction").and_then(Value::as_str).unwrap_or("down");
    let amt = body.get("amount").and_then(Value::as_f64).unwrap_or(500.0);
    json_result(engine.scroll(&tab_id, dir, amt).await)
}

async fn screenshot_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.screenshot(&tab_id).await)
}

async fn evaluate_tab(State(engine): State<BrowserEngine>, headers: HeaderMap, Path(tab_id): Path<String>, Json(body): Json<Value>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    let expr = body.get("expression").and_then(Value::as_str).unwrap_or("null");
    json_result(engine.evaluate(&tab_id, expr, body.get("timeoutMs").and_then(Value::as_u64)).await)
}

#[derive(Deserialize)]
struct YoutubeReq {
    url: String,
}

async fn youtube_transcript(State(engine): State<BrowserEngine>, headers: HeaderMap, Json(req): Json<YoutubeReq>) -> Response {
    if let Err(r) = check_auth(&engine, &headers) {
        return r;
    }
    json_result(engine.plugins.fetch_youtube_transcript(&req.url).await)
}
