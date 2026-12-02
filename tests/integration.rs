use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tempfile::tempdir;
use tower::ServiceExt;

use camofox_win::config::{AppConfig, BrowserMode};
use camofox_win::diagnostics::{redact_secrets, DiagnosticsLogger};
use camofox_win::engine::{normalize_cookies_for_firefox, BrowserEngine};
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
fn b2_cookie_normalization_fixes_negative_expiry_and_far_future() {
    let raw = vec![
        json!({
            "name": "session_cookie",
            "value": "1",
            "domain": "example.com",
            "path": "/",
            "expires": -1,
            "httpOnly": false,
            "secure": false,
            "sameSite": "Lax"
        }),
        json!({
            "name": "far_future",
            "value": "2",
            "url": "https://sub.example.com/app",
            "expires": 9_999_999_999_i64,
            "sameSite": "None"
        }),
    ];
    let normalized = normalize_cookies_for_firefox(&raw);
    assert_eq!(normalized.len(), 2);
    // -1 must be omitted so Firefox treats it as a valid session cookie
    assert!(normalized[0].get("expires").is_none());
    assert_eq!(normalized[0]["domain"], "example.com");
    // url-derived domain + clamped expiry + forced secure=true for SameSite=None
    assert_eq!(normalized[1]["domain"], "sub.example.com");
    assert_eq!(normalized[1]["path"], "/app");
    assert_eq!(normalized[1]["secure"], true);
    let exp = normalized[1]["expires"].as_u64().unwrap();
    assert!(exp < 9_999_999_999);
}

#[test]
fn auto_log_debugger_records_redacts_and_diagnoses() {
    let dir = tempdir().unwrap();
    let prof = dir.path().join("profiles").join("demo");
    std::fs::create_dir_all(&prof).unwrap();
    std::fs::write(prof.join("parent.lock"), b"").unwrap();

    let logger = DiagnosticsLogger::new(dir.path());
    logger.error(
        "launch",
        "failed with Bearer supersecret123 and Juggler pipe error",
        json!({ "password": "mypassword", "mode": "headed" }),
    );
    let events = logger.recent_events(10);
    assert_eq!(events.len(), 1);
    assert!(!events[0].message.contains("supersecret123"));
    assert_eq!(events[0].data["password"], "[REDACTED]");
    assert_eq!(redact_secrets("token ibk_abc123 done"), "token ibk_[REDACTED] done");

    let md = logger.build_markdown_report(None, &json!({"running": false}), 10);
    assert!(md.contains("Auto-Debugger Diagnostic Report"));
    assert!(md.contains("parent.lock"));
    assert!(md.contains("Juggler pipe"));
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
async fn mcp_protocol_and_rest_router_expose_all_35_tools_and_friendly_errors() {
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
    assert_eq!(tools.len(), 35);
    assert_eq!(tool_definitions().len(), 35);
    assert!(tools.iter().any(|t| t["name"] == "camofox_set_mode"));
    assert!(tools.iter().any(|t| t["name"] == "camofox_shutdown"));
    assert!(tools.iter().any(|t| t["name"] == "camofox_prewarm"));
    assert!(tools.iter().any(|t| t["name"] == "camofox_diagnostics"));
    assert_eq!(LIFECYCLE_EVENTS.len(), 30);

    let app = build_router(engine);
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // B12: unknown snake_case field returns friendly 400 with camelCase hint
    let bad_json = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/tabs")
                .header("Authorization", "Bearer secret-token")
                .header("Content-Type", "application/json")
                .body(Body::from(r#"{"url":"https://example.com","user_id":"wrong"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);

    // Diagnostics route works with Bearer auth
    let diag = app
        .oneshot(
            Request::builder()
                .uri("/diagnostics")
                .header("Authorization", "Bearer secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(diag.status(), StatusCode::OK);
}
