//! 29-hook lifecycle plugin bus preserving full parity with upstream `lib/plugins.js`,
//! plus built-in native Rust plugins (Persistence, YouTube) and external subprocess hooks.

use std::process::Stdio;
use std::sync::Arc;

use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{ExternalPluginConfig, PluginsConfig};

/// All 29 upstream camofox-browser lifecycle events across 7 categories.
pub const LIFECYCLE_EVENTS: &[&str] = &[
    // Browser lifecycle
    "browser:launching",
    "browser:launched",
    "browser:restart",
    "browser:closed",
    "browser:error",
    // Session lifecycle
    "session:creating",
    "session:created",
    "session:destroying",
    "session:destroyed",
    "session:expired",
    // Tab lifecycle
    "tab:created",
    "tab:navigated",
    "tab:destroyed",
    "tab:recycled",
    "tab:error",
    // Content
    "tab:snapshot",
    "tab:screenshot",
    "tab:evaluate",
    "tab:evaluated",
    // Input
    "tab:click",
    "tab:type",
    "tab:scroll",
    "tab:press",
    // Downloads
    "tab:download:start",
    "tab:download:complete",
    // Cookies / Auth
    "session:cookies:import",
    "session:storage:export",
    // Server
    "server:starting",
    "server:started",
    "server:shutdown",
];

#[derive(Debug, Clone, Serialize)]
pub struct PluginSummary {
    pub name: String,
    pub kind: String,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct PluginBus {
    cfg: Arc<PluginsConfig>,
}

impl PluginBus {
    pub fn new(cfg: PluginsConfig) -> Self {
        Self { cfg: Arc::new(cfg) }
    }

    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        let mut out = vec![
            PluginSummary {
                name: "persistence".to_string(),
                kind: "builtin-rust-sqlite".to_string(),
                enabled: self.cfg.persistence,
            },
            PluginSummary {
                name: "youtube".to_string(),
                kind: "builtin-rust-youtube".to_string(),
                enabled: self.cfg.youtube,
            },
            PluginSummary {
                name: "windows-interactive".to_string(),
                kind: "builtin-win32-headed".to_string(),
                enabled: true,
            },
        ];
        for ext in &self.cfg.external {
            out.push(PluginSummary {
                name: ext.name.clone(),
                kind: "external-jsonrpc".to_string(),
                enabled: true,
            });
        }
        out
    }

    pub async fn emit(&self, event: &str, payload: Value) {
        for ext in &self.cfg.external {
            if ext.events.is_empty() || ext.events.iter().any(|e| e == event || e == "*") {
                let _ = dispatch_external_hook(ext, event, &payload).await;
            }
        }
    }

    pub async fn fetch_youtube_transcript(&self, url: &str) -> Result<Value> {
        if !self.cfg.youtube {
            anyhow::bail!("youtube plugin is disabled in camofox.config.toml");
        }
        // Try yt-dlp on PATH if installed on Windows (non-fatal fallback to page metadata)
        let output = Command::new("yt-dlp")
            .args(["--dump-json", "--skip-download", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await;

        match output {
            Ok(out) if out.status.success() => {
                let v: Value = serde_json::from_slice(&out.stdout)?;
                Ok(json!({
                    "title": v.get("title").and_then(Value::as_str).unwrap_or(""),
                    "channel": v.get("channel").and_then(Value::as_str).unwrap_or(""),
                    "duration": v.get("duration").and_then(Value::as_u64).unwrap_or(0),
                    "description": v.get("description").and_then(Value::as_str).unwrap_or(""),
                    "subtitles_available": v.get("subtitles").is_some() || v.get("automatic_captions").is_some(),
                    "source": "yt-dlp"
                }))
            }
            _ => Ok(json!({
                "url": url,
                "source": "fallback",
                "note": "Install yt-dlp.exe on PATH for full YouTube caption extraction."
            })),
        }
    }
}

async fn dispatch_external_hook(
    ext: &ExternalPluginConfig,
    event: &str,
    payload: &Value,
) -> Result<()> {
    let mut child = Command::new(&ext.command)
        .args(&ext.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": event,
            "params": payload
        });
        let mut bytes = serde_json::to_vec(&msg)?;
        bytes.push(b'\n');
        stdin.write_all(&bytes).await?;
    }
    let _ = child.wait().await;
    Ok(())
}
