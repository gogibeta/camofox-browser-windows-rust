use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tempfile::tempdir;
use tower::ServiceExt;

use camofox_win::config::{AppConfig, BrowserMode};
use camofox_win::engine::BrowserEngine;
use camofox_win::fast_lane::detect_escalation_reason;
use camofox_win::macros::{expand_macro, resolve_url_or_macro, SUPPORTED_MACROS};
use camofox_win::mcp::handle_mcp_request;
use camofox_win::plugins::LIFECYCLE_EVENTS;
use camofox_win::server::build_router;
use camofox_win::storage::PersistenceStore;
use camofox_win::tools::tool_definitions;

#[test]
fn all_14_macros_expand_cleanly() {
    assert_eq!(SUPPORTED_MACROS.len(), 14);
    for m in SUPPORTED_MACROS {
        let url = expand_macro(m, "rust browser").expect("macro must expand");
        assert!(url.starts_with("https://"), "macro {m} -> {url}");
    }
    assert_eq!(
        resolve_url_or_macro("@google_search rust", None),
        "https://www.google.com/search?q=rust"
    );
}

#[test]
fn fast_lane_detects_cloudflare_and_js_shells() {
    assert!(detect_escalation_reason(403, "text/html", "Forbidden").is_some());
    assert!(
        detect_escalation_reason(200, "text/html", "<title>Just a moment...</title>").is_some()
    );
    assert!(detect_escalation_reason(
        200,
        "text/html",
        "<html><body><script>app()</script></body></html>"
    )
    .is_some());
    assert!(detect_escalation_reason(
        200,
        "application/json",
        r#"{"ok":true,"items":[1,2,3]}"#
    )
    .is_none());
}

#[test]
fn sqlite_persistence_preserves_mode_and_cookies() {
    let dir = tempdir().unwrap();
    let store = PersistenceStore::open(&dir.path().join("camofox.db")).unwrap();
    let cookies = vec![json!({ "name": "sid", "value": "abc123", "domain": ".example.com" })];
    store
        .upsert_session("agent-1", BrowserMode::Headless, &cookies, &json!({}))
        .unwrap();
    store.set_mode("agent-1", BrowserMode::Headed).unwrap();

    let rec = store.load_session("agent-1").unwrap().unwrap();
    assert_eq!(rec.mode, BrowserMode::Headed);
    let loaded_cookies: Vec<Value> = serde_json::from_str(&rec.cookies_json).unwrap();
    assert_eq!(loaded_cookies.len(), 1);
    assert_eq!(loaded_cookies[0]["name"], "sid");
}

#[tokio::test]
async fn mcp_protocol_and_rest_router_expose_all_32_tools_and_lifecycle_hooks() {
    let dir = tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.access_key = Some("secret-token".to_string());

    let engine = BrowserEngine::new(cfg).unwrap();

    let init = handle_mcp_request(
        &engine,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
        "test-user",
    )
    .await
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "camofox-win");

    let list = handle_mcp_request(
        &engine,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        "test-user",
    )
    .await
    .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 32);
    assert_eq!(tool_definitions().len(), 32);
    assert!(tools.iter().any(|t| t["name"] == "camofox_set_mode"));
    assert_eq!(LIFECYCLE_EVENTS.len(), 30);

    let app = build_router(engine);
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let unauth = app
        .clone()
        .oneshot(Request::builder().uri("/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/status")
                .header("Authorization", "Bearer secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
}
