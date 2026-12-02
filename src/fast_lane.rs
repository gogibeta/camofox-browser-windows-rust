//! Two-tier Fast TLS Lane (inspired by `hyperresearch-rust/src/core/escalation.rs`).
//!
//! Fetches static/JSON/macro pages in ~15 MB RAM without spawning Camoufox, and detects
//! Cloudflare, JS-required SPAs, or anti-bot interstitials so the engine automatically
//! escalates to the full Camoufox C++ browser only when needed.

use std::time::Duration;

use anyhow::Result;
use reqwest::Client;
use scraper::{Html, Selector};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct FastFetchOutcome {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub title: String,
    pub text: String,
    pub needs_browser_escalation: bool,
    pub escalation_reason: Option<String>,
}

#[derive(Clone)]
pub struct FastLaneClient {
    client: Client,
}

impl FastLaneClient {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(8))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:135.0) Gecko/20100101 Firefox/135.0")
            .build()?;
        Ok(Self { client })
    }

    pub async fn fetch(&self, url: &str) -> Result<FastFetchOutcome> {
        let resp = self
            .client
            .get(url)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,application/json;q=0.8,*/*;q=0.7",
            )
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await?;

        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("text/html")
            .to_string();
        let body = resp.text().await?;

        if let Some(reason) = detect_escalation_reason(status, &content_type, &body) {
            return Ok(FastFetchOutcome {
                url: final_url,
                status,
                content_type,
                title: String::new(),
                text: String::new(),
                needs_browser_escalation: true,
                escalation_reason: Some(reason),
            });
        }

        if content_type.contains("application/json") {
            return Ok(FastFetchOutcome {
                url: final_url,
                status,
                content_type,
                title: "JSON Response".to_string(),
                text: body,
                needs_browser_escalation: false,
                escalation_reason: None,
            });
        }

        let (title, text) = extract_readable_text(&body);
        Ok(FastFetchOutcome {
            url: final_url,
            status,
            content_type,
            title,
            text,
            needs_browser_escalation: false,
            escalation_reason: None,
        })
    }
}

pub fn detect_escalation_reason(status: u16, content_type: &str, body: &str) -> Option<String> {
    if matches!(status, 403 | 429 | 503) {
        return Some(format!("HTTP {status} anti-bot/rate-limit response"));
    }
    let lower = body.to_ascii_lowercase();
    let challenge_markers = [
        "just a moment...",
        "cf-browser-verification",
        "challenges.cloudflare.com",
        "turnstile",
        "datadome",
        "px-captcha",
        "enable javascript and cookies to continue",
        "checking your browser before accessing",
    ];
    for marker in challenge_markers {
        if lower.contains(marker) {
            return Some(format!("anti-bot challenge detected ({marker})"));
        }
    }
    if content_type.contains("text/html") && body.len() < 400 && lower.contains("<script") {
        return Some("JS-only shell requires full browser rendering".to_string());
    }
    None
}

fn extract_readable_text(html: &str) -> (String, String) {
    let doc = Html::parse_document(html);
    let title = Selector::parse("title")
        .ok()
        .and_then(|sel| doc.select(&sel).next())
        .map(|el| el.text().collect::<String>().trim().to_string())
        .unwrap_or_default();

    let body_sel = Selector::parse("body").ok();
    let raw = match body_sel.and_then(|sel| doc.select(&sel).next()) {
        Some(body) => body.text().collect::<Vec<_>>().join(" "),
        None => doc.root_element().text().collect::<Vec<_>>().join(" "),
    };
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (title, compact)
}
