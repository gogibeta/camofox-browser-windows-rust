//! Auto Log Debugger & Diagnostic Bundle Exporter.
//!
//! Automatically records structured JSONL events (launches, Juggler errors, cookie verification,
//! RSS caps, MCP/REST tool errors) to `<data_dir>/logs/camofox.jsonl` with secret redaction,
//! and produces a paste-ready Markdown diagnostic report via `camofox debug`, `GET /diagnostics`,
//! and the `camofox_diagnostics` MCP tool.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024; // 5 MB rolling cap

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub ts: String,
    pub level: String,
    pub category: String,
    pub message: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone)]
pub struct DiagnosticsLogger {
    log_path: PathBuf,
    data_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl DiagnosticsLogger {
    pub fn new(data_dir: &Path) -> Self {
        let log_dir = data_dir.join("logs");
        let _ = fs::create_dir_all(&log_dir);
        Self {
            log_path: log_dir.join("camofox.jsonl"),
            data_dir: data_dir.to_path_buf(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn record(&self, level: &str, category: &str, message: &str, data: Value) {
        let event = LogEvent {
            ts: Utc::now().to_rfc3339(),
            level: level.to_string(),
            category: category.to_string(),
            message: redact_secrets(message),
            data: redact_value(&data),
        };
        let Ok(line) = serde_json::to_string(&event) else {
            return;
        };
        let _guard = self.lock.lock().ok();
        if let Ok(meta) = fs::metadata(&self.log_path) {
            if meta.len() > MAX_LOG_BYTES {
                let rotated = self.log_path.with_extension("jsonl.prev");
                let _ = fs::rename(&self.log_path, rotated);
            }
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn info(&self, category: &str, message: &str, data: Value) {
        self.record("INFO", category, message, data);
    }

    pub fn warn(&self, category: &str, message: &str, data: Value) {
        self.record("WARN", category, message, data);
    }

    pub fn error(&self, category: &str, message: &str, data: Value) {
        self.record("ERROR", category, message, data);
    }

    pub fn recent_events(&self, limit: usize) -> Vec<LogEvent> {
        let Ok(raw) = fs::read_to_string(&self.log_path) else {
            return Vec::new();
        };
        let mut events: Vec<LogEvent> = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<LogEvent>(l).ok())
            .collect();
        if events.len() > limit {
            events = events.split_off(events.len() - limit);
        }
        events
    }

    pub fn find_stale_profile_locks(&self) -> Vec<PathBuf> {
        let mut locks = Vec::new();
        let profiles_dir = self.data_dir.join("profiles");
        if let Ok(entries) = fs::read_dir(&profiles_dir) {
            for entry in entries.flatten() {
                let lock = entry.path().join("parent.lock");
                if lock.exists() {
                    locks.push(lock);
                }
            }
        }
        locks
    }

    pub fn auto_diagnose(&self, events: &[LogEvent]) -> Vec<String> {
        let mut hints = Vec::new();
        let locks = self.find_stale_profile_locks();
        if !locks.is_empty() {
            hints.push(format!(
                "Found {} profile parent.lock file(s) ({}). If no Camoufox window is open, stale locks can block launches; camofox auto-cleans them on next launch.",
                locks.len(),
                locks
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for ev in events.iter().rev().take(40) {
            let msg = ev.message.to_ascii_lowercase();
            if msg.contains("juggler pipe") || msg.contains("0xc0000409") {
                hints.push("Juggler pipe launch error seen recently: ensure you are on camofox-win >= 0.2.0 (passes -wait-for-browser and PW_PIPE_READ/PW_PIPE_WRITE) and run `camofox_shutdown` or kill stray camoufox.exe processes.".to_string());
                break;
            }
        }
        for ev in events.iter().rev().take(40) {
            if ev.category == "cookies" && ev.level == "WARN" {
                hints.push("Cookie verification mismatch detected: ensure cookie domain matches page host and Secure=true when SameSite=None.".to_string());
                break;
            }
        }
        if hints.is_empty() {
            hints.push("No critical anomalies detected in recent logs.".to_string());
        }
        hints
    }

    pub fn build_report(
        &self,
        config_source: Option<&Path>,
        engine_status: &Value,
        tail: usize,
    ) -> Value {
        let events = self.recent_events(tail);
        let hints = self.auto_diagnose(&events);
        let stale_locks: Vec<String> = self
            .find_stale_profile_locks()
            .into_iter()
            .map(|p| p.display().to_string())
            .collect();

        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logFile": self.log_path,
            "configLoadedFrom": config_source.map(|p| p.display().to_string()).unwrap_or_else(|| "built-in defaults".to_string()),
            "engineStatus": engine_status,
            "profileLocks": stale_locks,
            "autoDiagnosis": hints,
            "recentEventsCount": events.len(),
            "recentEvents": events,
        })
    }

    pub fn build_markdown_report(
        &self,
        config_source: Option<&Path>,
        engine_status: &Value,
        tail: usize,
    ) -> String {
        let report = self.build_report(config_source, engine_status, tail);
        let mut md = String::new();
        md.push_str("# camofox-win Auto-Debugger Diagnostic Report\n\n");
        md.push_str(&format!(
            "- **Version:** `{}` ({}/{})\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        md.push_str(&format!(
            "- **Config loaded from:** `{}`\n",
            report["configLoadedFrom"].as_str().unwrap_or("defaults")
        ));
        md.push_str(&format!(
            "- **Log file:** `{}`\n",
            self.log_path.display()
        ));
        md.push_str(&format!(
            "- **Engine status:** `{}`\n\n",
            serde_json::to_string(engine_status).unwrap_or_default()
        ));
        md.push_str("## Auto-Diagnosis Hints\n");
        if let Some(hints) = report["autoDiagnosis"].as_array() {
            for h in hints {
                md.push_str(&format!("- {}\n", h.as_str().unwrap_or("")));
            }
        }
        md.push_str("\n## Recent Events\n```jsonl\n");
        if let Some(evs) = report["recentEvents"].as_array() {
            for ev in evs {
                if let Ok(s) = serde_json::to_string(ev) {
                    md.push_str(&s);
                    md.push('\n');
                }
            }
        }
        md.push_str("```\n");
        md
    }
}

pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in ["Bearer ", "ibk_", "gho_", "ghp_"] {
        while let Some(idx) = out.find(prefix) {
            let start = idx + prefix.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',')
                .map(|o| start + o)
                .unwrap_or(out.len());
            if out[start..end] == *"[REDACTED]" {
                break;
            }
            out.replace_range(start..end, "[REDACTED]");
        }
    }
    out
}

fn redact_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                let kl = k.to_ascii_lowercase();
                if kl.contains("password") || kl.contains("secret") || kl.contains("token") || kl.contains("key") {
                    out.insert(k.clone(), Value::String("[REDACTED]".to_string()));
                } else {
                    out.insert(k.clone(), redact_value(val));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}
