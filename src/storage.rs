//! Bundled SQLite (WAL mode) persistence for sessions, cookies, localStorage, and mode state.
//! Enables seamless Headless <-> Headed session handoff without losing logins.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::BrowserMode;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub user_id: String,
    pub mode: BrowserMode,
    pub cookies_json: String,
    pub local_storage_json: String,
    pub updated_at: String,
}

#[derive(Clone)]
pub struct PersistenceStore {
    conn: Arc<Mutex<Connection>>,
}

impl PersistenceStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS sessions (
                 user_id TEXT PRIMARY KEY,
                 mode TEXT NOT NULL DEFAULT 'headless',
                 cookies_json TEXT NOT NULL DEFAULT '[]',
                 local_storage_json TEXT NOT NULL DEFAULT '{}',
                 updated_at TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn upsert_session(
        &self,
        user_id: &str,
        mode: BrowserMode,
        cookies: &[Value],
        local_storage: &Value,
    ) -> Result<()> {
        let mode_str = match mode {
            BrowserMode::Headless => "headless",
            BrowserMode::Headed => "headed",
        };
        let cookies_json = serde_json::to_string(cookies)?;
        let ls_json = serde_json::to_string(local_storage)?;
        let now = Utc::now().to_rfc3339();
        let guard = self.conn.lock().expect("sqlite lock poisoned");
        guard.execute(
            "INSERT INTO sessions (user_id, mode, cookies_json, local_storage_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id) DO UPDATE SET
               mode = excluded.mode,
               cookies_json = excluded.cookies_json,
               local_storage_json = excluded.local_storage_json,
               updated_at = excluded.updated_at",
            params![user_id, mode_str, cookies_json, ls_json, now],
        )?;
        Ok(())
    }

    pub fn load_session(&self, user_id: &str) -> Result<Option<SessionRecord>> {
        let guard = self.conn.lock().expect("sqlite lock poisoned");
        let mut stmt = guard.prepare(
            "SELECT user_id, mode, cookies_json, local_storage_json, updated_at
             FROM sessions WHERE user_id = ?1",
        )?;
        let mut rows = stmt.query(params![user_id])?;
        if let Some(row) = rows.next()? {
            let mode_raw: String = row.get(1)?;
            let mode = if mode_raw == "headed" {
                BrowserMode::Headed
            } else {
                BrowserMode::Headless
            };
            Ok(Some(SessionRecord {
                user_id: row.get(0)?,
                mode,
                cookies_json: row.get(2)?,
                local_storage_json: row.get(3)?,
                updated_at: row.get(4)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn set_mode(&self, user_id: &str, mode: BrowserMode) -> Result<()> {
        let existing = self.load_session(user_id)?;
        let cookies: Vec<Value> = existing
            .as_ref()
            .and_then(|s| serde_json::from_str(&s.cookies_json).ok())
            .unwrap_or_default();
        let ls: Value = existing
            .as_ref()
            .and_then(|s| serde_json::from_str(&s.local_storage_json).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        self.upsert_session(user_id, mode, &cookies, &ls)
    }
}
