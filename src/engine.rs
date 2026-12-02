//! Camoufox + camoufox-juggler Windows-native browser controller (v0.2.0).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use camoufox::builder::{HeadlessMode, LaunchOptions, ProxyConfig};
use camoufox_core::os::SupportedOs;
use camoufox_juggler::cloudflare::{self, CloudflareOptions};
use camoufox_juggler::{launch_with_juggler, JugglerBrowser, JugglerPage, Modifiers, MouseButton};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;

use crate::config::{AppConfig, BrowserMode};
use crate::diagnostics::DiagnosticsLogger;
use crate::fast_lane::FastLaneClient;
use crate::macros::{is_fast_lane_macro, resolve_url_or_macro};
use crate::plugins::PluginBus;
use crate::storage::PersistenceStore;
use crate::win32::{measure_process_tree_rss, BrowserJobObject, ProcessTreeMemory};

const MAX_FIREFOX_COOKIE_DAYS: u64 = 399;

#[derive(Debug, Clone, Serialize)]
pub struct TabInfo {
    pub tab_id: String,
    pub user_id: String,
    pub session_key: String,
    pub url: String,
    pub mode: BrowserMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub running: bool,
    pub mode: BrowserMode,
    pub open_tabs: usize,
    pub idle_secs: u64,
    pub rss_threshold_mb: u64,
    pub memory: Option<ProcessTreeMemory>,
}

struct ManagedTab {
    user_id: String,
    session_key: String,
    page: Arc<JugglerPage>,
}

struct RuntimeState {
    browser: Option<JugglerBrowser>,
    job: Option<BrowserJobObject>,
    active_mode: BrowserMode,
    tabs: HashMap<String, ManagedTab>,
    last_activity: Instant,
}

#[derive(Clone)]
pub struct BrowserEngine {
    pub config: Arc<AppConfig>,
    pub store: PersistenceStore,
    pub plugins: PluginBus,
    pub fast_lane: FastLaneClient,
    pub diagnostics: DiagnosticsLogger,
    state: Arc<Mutex<RuntimeState>>,
}

impl BrowserEngine {
    pub fn new(config: AppConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        std::fs::create_dir_all(config.profiles_dir())?;
        std::fs::create_dir_all(config.uploads_dir())?;
        std::fs::create_dir_all(config.screenshots_dir())?;

        let diagnostics = DiagnosticsLogger::new(&config.data_dir);
        let store = PersistenceStore::open(&config.db_path())?;
        let plugins = PluginBus::new(config.plugins.clone());
        let fast_lane = FastLaneClient::new()?;
        let default_mode = config.default_mode;

        diagnostics.info(
            "startup",
            "BrowserEngine initialized",
            json!({
                "mode": default_mode,
                "configLoadedFrom": config.loaded_from.as_ref().map(|p| p.display().to_string()),
                "rssCapMb": config.browser_rss_restart_threshold_mb,
                "idleShutdownSecs": config.idle_shutdown_secs
            }),
        );

        let engine = Self {
            config: Arc::new(config),
            store,
            plugins,
            fast_lane,
            diagnostics,
            state: Arc::new(Mutex::new(RuntimeState {
                browser: None,
                job: BrowserJobObject::new(),
                active_mode: default_mode,
                tabs: HashMap::new(),
                last_activity: Instant::now(),
            })),
        };

        engine.spawn_supervisor_loop();
        Ok(engine)
    }

    fn spawn_supervisor_loop(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            loop {
                interval.tick().await;
                let idle_limit = engine.config.idle_shutdown_secs;
                let rss_cap = engine.config.browser_rss_restart_threshold_mb;

                let mut guard = engine.state.lock().await;
                let Some(browser) = guard.browser.as_ref() else {
                    continue;
                };

                if idle_limit > 0
                    && guard.tabs.is_empty()
                    && guard.last_activity.elapsed() >= Duration::from_secs(idle_limit)
                {
                    tracing::info!("idle timeout reached ({idle_limit}s); shutting down Camoufox");
                    engine.diagnostics.info(
                        "lifecycle",
                        "Idle timeout reached; shutting down Camoufox",
                        json!({ "idleSecs": idle_limit }),
                    );
                    if let Some(mut b) = guard.browser.take() {
                        let _ = b.close().await;
                    }
                    drop(guard);
                    engine
                        .plugins
                        .emit("browser:closed", json!({ "reason": "idle_timeout" }))
                        .await;
                    continue;
                }

                if rss_cap > 0 {
                    if let Some(pid) = browser.id() {
                        if let Some(mem) = measure_process_tree_rss(pid) {
                            if mem.total_rss_mb >= rss_cap {
                                tracing::warn!(
                                    rss_mb = mem.total_rss_mb,
                                    cap_mb = rss_cap,
                                    "Camoufox tree RSS exceeded cap; restarting browser"
                                );
                                engine.diagnostics.warn(
                                    "memory",
                                    "Camoufox tree RSS exceeded cap; terminating & restarting",
                                    json!({ "rssMb": mem.total_rss_mb, "capMb": rss_cap }),
                                );
                                guard.tabs.clear();
                                if let Some(mut b) = guard.browser.take() {
                                    let _ = b.close().await;
                                }
                                if let Some(job) = guard.job.as_ref() {
                                    job.terminate_all();
                                }
                                guard.job = BrowserJobObject::new();
                                drop(guard);
                                engine
                                    .plugins
                                    .emit(
                                        "browser:restart",
                                        json!({ "reason": "rss_threshold", "rss_mb": mem.total_rss_mb }),
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        });
    }

    pub async fn status(&self) -> EngineStatus {
        let guard = self.state.lock().await;
        let memory = guard
            .browser
            .as_ref()
            .and_then(|b| b.id())
            .and_then(measure_process_tree_rss);
        EngineStatus {
            running: guard.browser.is_some(),
            mode: guard.active_mode,
            open_tabs: guard.tabs.len(),
            idle_secs: guard.last_activity.elapsed().as_secs(),
            rss_threshold_mb: self.config.browser_rss_restart_threshold_mb,
            memory,
        }
    }

    pub fn profile_dir_for(&self, user_id: &str) -> PathBuf {
        let safe_user: String = user_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.config.profiles_dir().join(safe_user)
    }

    /// B4 fix: remove stale `parent.lock` if no browser owned by this engine is running.
    fn clear_stale_profile_lock(&self, profile_dir: &Path) {
        let lock = profile_dir.join("parent.lock");
        if lock.exists() {
            match std::fs::remove_file(&lock) {
                Ok(()) => {
                    self.diagnostics.warn(
                        "profile",
                        "Removed stale parent.lock before launch",
                        json!({ "lock": lock.display().to_string() }),
                    );
                }
                Err(e) => {
                    self.diagnostics.warn(
                        "profile",
                        "Could not remove parent.lock (likely held by an active Camoufox process)",
                        json!({ "lock": lock.display().to_string(), "error": e.to_string() }),
                    );
                }
            }
        }
    }

    pub fn build_launch_options(&self, mode: BrowserMode, user_id: &str) -> LaunchOptions {
        let mut prefs: BTreeMap<String, Value> = BTreeMap::new();
        // Lean Gecko RAM prefs
        prefs.insert(
            "dom.ipc.processCount".to_string(),
            json!(self.config.max_content_processes),
        );
        prefs.insert("browser.sessionhistory.max_total_viewers".to_string(), json!(0));
        prefs.insert("browser.cache.disk.enable".to_string(), json!(false));
        prefs.insert("browser.cache.memory.capacity".to_string(), json!(32768));
        prefs.insert("network.prefetch-next".to_string(), json!(false));
        prefs.insert("network.dns.disablePrefetch".to_string(), json!(true));
        prefs.insert("network.http.speculative-parallel-limit".to_string(), json!(0));
        prefs.insert("toolkit.telemetry.enabled".to_string(), json!(false));

        // B3 fix: force window.open() to open real tabs inside the same window
        prefs.insert("browser.link.open_newwindow".to_string(), json!(3));
        prefs.insert("browser.link.open_newwindow.restriction".to_string(), json!(0));
        prefs.insert("dom.disable_open_during_load".to_string(), json!(false));

        let proxy = self.config.proxy_url.as_ref().map(|server| ProxyConfig {
            server: server.clone(),
            username: self.config.proxy_username.clone(),
            password: self.config.proxy_password.clone(),
            bypass: None,
        });

        let profile_dir = self.profile_dir_for(user_id);

        LaunchOptions {
            os: vec![SupportedOs::Windows],
            headless: match mode {
                BrowserMode::Headless => HeadlessMode::On,
                BrowserMode::Headed => HeadlessMode::Off,
            },
            block_images: mode == BrowserMode::Headless && self.config.headless_block_images,
            geoip: if self.config.geoip_auto {
                Some(None)
            } else {
                None
            },
            humanize: if self.config.humanize_input {
                Some(None)
            } else {
                None
            },
            enable_cache: false,
            executable_path: self.config.executable_path.clone(),
            firefox_user_prefs: prefs,
            proxy,
            persistent_profile: if self.config.plugins.persistence {
                Some(profile_dir)
            } else {
                None
            },
            ..Default::default()
        }
    }

    async fn ensure_browser(&self, requested_mode: Option<BrowserMode>, user_id: &str) -> Result<()> {
        let mut guard = self.state.lock().await;
        guard.last_activity = Instant::now();
        let target_mode = requested_mode.unwrap_or(guard.active_mode);

        if guard.browser.is_some() && guard.active_mode == target_mode {
            return Ok(());
        }

        if let Some(mut old) = guard.browser.take() {
            guard.tabs.clear();
            let _ = old.close().await;
            if let Some(job) = guard.job.as_ref() {
                job.terminate_all();
            }
            guard.job = BrowserJobObject::new();
        }

        let profile_dir = self.profile_dir_for(user_id);
        self.clear_stale_profile_lock(&profile_dir);

        let opts = self.build_launch_options(target_mode, user_id);
        self.diagnostics.info(
            "launch",
            "Launching Camoufox via native Windows Juggler pipe",
            json!({ "mode": target_mode, "userId": user_id, "profileDir": profile_dir }),
        );

        let browser = match launch_with_juggler(&opts).await {
            Ok(b) => b,
            Err(e) => {
                // B4 fix: clean up any stray process tree and lock on failure
                if let Some(job) = guard.job.as_ref() {
                    job.terminate_all();
                }
                guard.job = BrowserJobObject::new();
                self.clear_stale_profile_lock(&profile_dir);
                let msg = format!("failed to launch Camoufox via Juggler: {e}");
                self.diagnostics.error(
                    "launch",
                    &msg,
                    json!({ "mode": target_mode, "userId": user_id }),
                );
                return Err(anyhow!(msg));
            }
        };

        if let Some(pid) = browser.id() {
            if let Some(job) = guard.job.as_ref() {
                job.attach_pid(pid);
            }
            self.diagnostics.info(
                "launch",
                "Camoufox launched and attached to Win32 Job Object",
                json!({ "pid": pid, "mode": target_mode }),
            );
        }

        guard.active_mode = target_mode;
        guard.browser = Some(browser);
        drop(guard);

        self.plugins
            .emit(
                "browser:launched",
                json!({ "mode": target_mode, "userId": user_id }),
            )
            .await;
        Ok(())
    }

    /// B8: Prewarm browser in headless or headed mode before first agent request.
    pub async fn prewarm(&self, user_id: &str, mode: Option<BrowserMode>) -> Result<Value> {
        self.ensure_browser(mode, user_id).await?;
        let st = self.status().await;
        Ok(json!({ "ok": true, "status": st }))
    }

    pub async fn set_mode(&self, user_id: &str, mode: BrowserMode) -> Result<Value> {
        let mut checkpoint_cookies: Vec<Value> = Vec::new();
        let mut active_urls: Vec<(String, String)> = Vec::new();

        {
            let guard = self.state.lock().await;
            for (tab_id, tab) in &guard.tabs {
                if tab.user_id == user_id {
                    if checkpoint_cookies.is_empty() {
                        if let Ok(c) = tab.page.cookies().await {
                            checkpoint_cookies = c;
                        }
                    }
                    if let Some(u) = tab.page.url() {
                        active_urls.push((tab_id.clone(), u));
                    }
                }
            }
        }

        if self.config.plugins.persistence {
            let _ = self
                .store
                .upsert_session(user_id, mode, &checkpoint_cookies, &json!({}));
        }

        {
            let mut guard = self.state.lock().await;
            if let Some(mut b) = guard.browser.take() {
                guard.tabs.clear();
                let _ = b.close().await;
            }
            if let Some(job) = guard.job.as_ref() {
                job.terminate_all();
            }
            guard.job = BrowserJobObject::new();
            guard.active_mode = mode;
        }

        let mut restored_tabs = Vec::new();
        if !active_urls.is_empty() {
            self.ensure_browser(Some(mode), user_id).await?;
            for (_, url) in active_urls {
                if let Ok(tab) = self
                    .create_tab(user_id, "default", &url, Some(mode), false, false)
                    .await
                {
                    if !checkpoint_cookies.is_empty() {
                        let _ = self
                            .import_cookies_json(user_id, &tab.tab_id, &checkpoint_cookies)
                            .await;
                    }
                    restored_tabs.push(tab);
                }
            }
        }

        self.diagnostics.info(
            "mode",
            "Switched browser display mode",
            json!({ "userId": user_id, "mode": mode, "restoredTabs": restored_tabs.len() }),
        );

        Ok(json!({
            "ok": true,
            "userId": user_id,
            "mode": mode,
            "restoredTabs": restored_tabs.len()
        }))
    }

    pub async fn fast_fetch(&self, target: &str, query: Option<&str>) -> Result<Value> {
        let resolved = resolve_url_or_macro(target, query);
        let outcome = self.fast_lane.fetch(&resolved).await?;
        Ok(serde_json::to_value(outcome)?)
    }

    async fn open_page_with_recovery(
        &self,
        user_id: &str,
        mode: Option<BrowserMode>,
        new_window: bool,
    ) -> Result<Arc<JugglerPage>> {
        self.ensure_browser(mode, user_id).await?;

        let attempt = self.open_page_once(new_window).await;
        match attempt {
            Ok(page) => Ok(page),
            Err(first_err) => {
                // B8 fix: auto-recover when external kill left a dead Juggler pipe handle
                self.diagnostics.warn(
                    "recovery",
                    "Browser handle dead; auto-relaunching Camoufox",
                    json!({ "error": first_err.to_string() }),
                );
                {
                    let mut guard = self.state.lock().await;
                    guard.tabs.clear();
                    if let Some(mut b) = guard.browser.take() {
                        let _ = b.close().await;
                    }
                    if let Some(job) = guard.job.as_ref() {
                        job.terminate_all();
                    }
                    guard.job = BrowserJobObject::new();
                }
                self.ensure_browser(mode, user_id).await?;
                self.open_page_once(new_window).await
            }
        }
    }

    async fn open_page_once(&self, new_window: bool) -> Result<Arc<JugglerPage>> {
        let mut guard = self.state.lock().await;
        guard.last_activity = Instant::now();
        let existing_page = if !new_window {
            guard.tabs.values().next().map(|t| t.page.clone())
        } else {
            None
        };
        let browser = guard
            .browser
            .as_ref()
            .ok_or_else(|| anyhow!("browser not initialized"))?;

        // B3 fix: reuse the existing window as a real tab unless newWindow=true
        if let Some(primary) = existing_page {
            browser
                .new_tab_in_window(&primary)
                .await
                .map_err(|e| anyhow!("failed to open new tab in window: {e}"))
        } else {
            browser
                .new_page()
                .await
                .map_err(|e| anyhow!("failed to open new page: {e}"))
        }
    }

    pub async fn create_tab(
        &self,
        user_id: &str,
        session_key: &str,
        url_or_macro: &str,
        mode: Option<BrowserMode>,
        allow_fast_lane: bool,
        new_window: bool,
    ) -> Result<TabInfo> {
        let resolved = resolve_url_or_macro(url_or_macro, None);
        let _ = (allow_fast_lane, is_fast_lane_macro(url_or_macro));

        let page = self.open_page_with_recovery(user_id, mode, new_window).await?;

        if self.config.plugins.persistence {
            if let Ok(Some(rec)) = self.store.load_session(user_id) {
                if let Ok(raw_cookies) = serde_json::from_str::<Vec<Value>>(&rec.cookies_json) {
                    let normalized = normalize_cookies_for_firefox(&raw_cookies);
                    if !normalized.is_empty() {
                        let _ = page.set_cookies(&normalized).await;
                    }
                }
            }
        }

        if !resolved.is_empty() && resolved != "about:blank" {
            let timeout = Duration::from_millis(self.config.new_page_timeout_ms);
            let _ = page.goto_with_timeout(&resolved, timeout).await;
            if let Ok(Some(_kind)) = cloudflare::detect_challenge(&page).await {
                solve_cloudflare_send(page.clone()).await;
            }
        }

        let tab_id = Uuid::new_v4().to_string();
        let active_mode = {
            let mut guard = self.state.lock().await;
            let m = guard.active_mode;
            guard.tabs.insert(
                tab_id.clone(),
                ManagedTab {
                    user_id: user_id.to_string(),
                    session_key: session_key.to_string(),
                    page: page.clone(),
                },
            );
            m
        };

        let final_url = page.url().unwrap_or(resolved);
        self.plugins
            .emit(
                "tab:created",
                json!({ "userId": user_id, "tabId": tab_id, "url": final_url, "newWindow": new_window }),
            )
            .await;

        Ok(TabInfo {
            tab_id,
            user_id: user_id.to_string(),
            session_key: session_key.to_string(),
            url: final_url,
            mode: active_mode,
        })
    }

    async fn get_page(&self, tab_id: &str) -> Result<Arc<JugglerPage>> {
        let mut guard = self.state.lock().await;
        guard.last_activity = Instant::now();
        guard
            .tabs
            .get(tab_id)
            .map(|t| t.page.clone())
            .ok_or_else(|| anyhow!("tab not found: {tab_id}"))
    }

    pub async fn list_tabs(&self, user_id: Option<&str>) -> Vec<TabInfo> {
        let guard = self.state.lock().await;
        let mode = guard.active_mode;
        guard
            .tabs
            .iter()
            .filter(|(_, t)| user_id.map(|u| t.user_id == u).unwrap_or(true))
            .map(|(id, t)| TabInfo {
                tab_id: id.clone(),
                user_id: t.user_id.clone(),
                session_key: t.session_key.clone(),
                url: t.page.url().unwrap_or_default(),
                mode,
            })
            .collect()
    }

    pub async fn close_tab(&self, tab_id: &str) -> Result<Value> {
        let removed = {
            let mut guard = self.state.lock().await;
            guard.last_activity = Instant::now();
            guard.tabs.remove(tab_id)
        };
        if let Some(tab) = removed {
            let _ = tab.page.close().await;
            self.plugins
                .emit(
                    "tab:destroyed",
                    json!({ "userId": tab.user_id, "tabId": tab_id, "reason": "closed" }),
                )
                .await;
            Ok(json!({ "ok": true, "tabId": tab_id }))
        } else {
            Err(anyhow!("tab not found: {tab_id}"))
        }
    }

    pub async fn navigate(&self, tab_id: &str, url_or_macro: &str, query: Option<&str>) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let prev = page.url().unwrap_or_default();
        let resolved = resolve_url_or_macro(url_or_macro, query);
        let timeout = Duration::from_millis(self.config.new_page_timeout_ms);
        page.goto_with_timeout(&resolved, timeout)
            .await
            .map_err(|e| anyhow!("navigation failed: {e}"))?;

        if let Ok(Some(_)) = cloudflare::detect_challenge(&page).await {
            solve_cloudflare_send(page.clone()).await;
        }
        let final_url = page.url().unwrap_or(resolved);
        self.plugins
            .emit(
                "tab:navigated",
                json!({ "tabId": tab_id, "url": final_url, "prevUrl": prev }),
            )
            .await;
        Ok(json!({ "ok": true, "tabId": tab_id, "url": final_url }))
    }

    pub async fn snapshot(&self, tab_id: &str) -> Result<Value> {
        self.snapshot_with_options(tab_id, 12_000, None).await
    }

    /// B10 fix: supports `maxChars` and optional `lang` filter to keep agent token usage lean.
    pub async fn snapshot_with_options(
        &self,
        tab_id: &str,
        max_chars: usize,
        lang: Option<&str>,
    ) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let lang_json = serde_json::to_string(&lang.unwrap_or(""))?;
        let script = format!(
            r#"(() => {{
            const wantLang = {lang_json}.toLowerCase();
            const interactive = 'a,button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="tab"],[contenteditable="true"]';
            let idx = 1;
            const refs = [];
            for (const el of document.querySelectorAll(interactive)) {{
                const rect = el.getBoundingClientRect();
                if (rect.width === 0 && rect.height === 0) continue;
                const ref = 'e' + (idx++);
                el.setAttribute('data-camofox-ref', ref);
                const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.placeholder || el.title || '').trim().slice(0, 120);
                refs.push({{
                    ref,
                    tag: el.tagName.toLowerCase(),
                    role: el.getAttribute('role') || el.tagName.toLowerCase(),
                    label,
                    href: el.href || null
                }});
            }}
            let rawText = '';
            if (wantLang) {{
                const matching = Array.from(document.querySelectorAll('[lang]'))
                    .filter(el => (el.getAttribute('lang') || '').toLowerCase().startsWith(wantLang))
                    .map(el => el.innerText || '')
                    .join(' ');
                rawText = matching.trim() || (document.body ? document.body.innerText : '');
            }} else {{
                rawText = document.body ? document.body.innerText : '';
            }}
            const text = rawText.replace(/\s+/g, ' ').trim().slice(0, {max_chars});
            return {{ title: document.title, url: location.href, refCount: refs.length, refs, text }};
        }})()"#
        );
        let val = page
            .evaluate(&script)
            .await
            .map_err(|e| anyhow!("snapshot failed: {e}"))?;
        self.plugins
            .emit("tab:snapshot", json!({ "tabId": tab_id }))
            .await;
        Ok(val)
    }

    pub async fn click(&self, tab_id: &str, ref_id: Option<&str>, selector: Option<&str>) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let css = resolve_target_selector(ref_id, selector)?;
        let coords = page
            .evaluate(&format!(
                r#"(() => {{
                    const el = document.querySelector({sel});
                    if (!el) return null;
                    el.scrollIntoView({{ block: 'center', inline: 'center' }});
                    const r = el.getBoundingClientRect();
                    return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }};
                }})()"#,
                sel = serde_json::to_string(&css)?
            ))
            .await
            .map_err(|e| anyhow!("click target lookup failed: {e}"))?;

        let x = coords.get("x").and_then(Value::as_f64).ok_or_else(|| anyhow!("element not found: {css}"))?;
        let y = coords.get("y").and_then(Value::as_f64).ok_or_else(|| anyhow!("element not found: {css}"))?;
        page.click(x, y)
            .await
            .map_err(|e| anyhow!("click failed: {e}"))?;
        self.plugins
            .emit("tab:click", json!({ "tabId": tab_id, "ref": ref_id, "selector": selector }))
            .await;
        Ok(json!({ "ok": true, "tabId": tab_id, "x": x, "y": y }))
    }

    pub async fn type_text(
        &self,
        tab_id: &str,
        text: &str,
        ref_id: Option<&str>,
        selector: Option<&str>,
        press_enter: bool,
    ) -> Result<Value> {
        if ref_id.is_some() || selector.is_some() {
            self.click(tab_id, ref_id, selector).await?;
        }
        let page = self.get_page(tab_id).await?;
        page.type_text(text)
            .await
            .map_err(|e| anyhow!("type failed: {e}"))?;
        if press_enter {
            page.press_key("Enter")
                .await
                .map_err(|e| anyhow!("press Enter failed: {e}"))?;
        }
        self.plugins
            .emit(
                "tab:type",
                json!({ "tabId": tab_id, "textLength": text.len(), "ref": ref_id }),
            )
            .await;
        Ok(json!({ "ok": true, "tabId": tab_id, "typed": text.len() }))
    }

    pub async fn press(&self, tab_id: &str, key: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.press_key(key)
            .await
            .map_err(|e| anyhow!("press key failed: {e}"))?;
        self.plugins
            .emit("tab:press", json!({ "tabId": tab_id, "key": key }))
            .await;
        Ok(json!({ "ok": true, "tabId": tab_id, "key": key }))
    }

    pub async fn scroll(&self, tab_id: &str, direction: &str, amount: f64) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let (dx, dy) = match direction {
            "up" => (0.0, -amount.abs()),
            "down" => (0.0, amount.abs()),
            "left" => (-amount.abs(), 0.0),
            "right" => (amount.abs(), 0.0),
            _ => (0.0, amount),
        };
        page.wheel(400.0, 400.0, dx, dy)
            .await
            .map_err(|e| anyhow!("scroll failed: {e}"))?;
        self.plugins
            .emit(
                "tab:scroll",
                json!({ "tabId": tab_id, "direction": direction, "amount": amount }),
            )
            .await;
        Ok(json!({ "ok": true, "tabId": tab_id, "deltaX": dx, "deltaY": dy }))
    }

    pub async fn mouse_wheel(&self, tab_id: &str, x: f64, y: f64, dx: f64, dy: f64) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.wheel(x, y, dx, dy)
            .await
            .map_err(|e| anyhow!("mouse wheel failed: {e}"))?;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn drag(&self, tab_id: &str, from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.mouse_move(from_x, from_y).await.map_err(|e| anyhow!("{e}"))?;
        page.mouse_down(from_x, from_y, MouseButton::Left, Modifiers(0), 1)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let steps = 8;
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let cx = from_x + (to_x - from_x) * t;
            let cy = from_y + (to_y - from_y) * t;
            page.mouse_move(cx, cy).await.map_err(|e| anyhow!("{e}"))?;
        }
        page.mouse_up(to_x, to_y, MouseButton::Left, Modifiers(0), 1)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn screenshot(&self, tab_id: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let file = self.config.screenshots_dir().join(format!("{tab_id}.png"));
        page.screenshot(&file)
            .await
            .map_err(|e| anyhow!("screenshot failed: {e}"))?;
        let bytes = std::fs::read(&file).context("reading screenshot bytes")?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        self.plugins
            .emit("tab:screenshot", json!({ "tabId": tab_id, "bytes": bytes.len() }))
            .await;
        Ok(json!({
            "ok": true,
            "tabId": tab_id,
            "mimeType": "image/png",
            "path": file,
            "base64": b64
        }))
    }

    pub async fn evaluate(&self, tab_id: &str, expression: &str, timeout_ms: Option<u64>) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let res = if let Some(ms) = timeout_ms {
            page.evaluate_with_timeout(expression, Duration::from_millis(ms))
                .await
        } else {
            page.evaluate(expression).await
        }
        .map_err(|e| anyhow!("evaluate failed: {e}"))?;
        Ok(json!({ "ok": true, "result": res }))
    }

    pub async fn activate(&self, tab_id: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.bring_to_front().await.map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn back(&self, tab_id: &str) -> Result<Value> {
        self.evaluate(tab_id, "history.back(); true", None).await
    }

    pub async fn forward(&self, tab_id: &str) -> Result<Value> {
        self.evaluate(tab_id, "history.forward(); true", None).await
    }

    pub async fn refresh(&self, tab_id: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.reload().await.map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn set_viewport(&self, tab_id: &str, width: u32, height: u32) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.set_viewport_size(width, height)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "width": width, "height": height }))
    }

    pub async fn add_init_script(&self, tab_id: &str, script: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.add_init_script(script)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn select_option(
        &self,
        tab_id: &str,
        ref_id: Option<&str>,
        selector: Option<&str>,
        value: &str,
    ) -> Result<Value> {
        let css = resolve_target_selector(ref_id, selector)?;
        let expr = format!(
            r#"(() => {{
                const el = document.querySelector({sel});
                if (!el) return {{ ok: false, error: 'select not found' }};
                el.value = {val};
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return {{ ok: true, value: el.value }};
            }})()"#,
            sel = serde_json::to_string(&css)?,
            val = serde_json::to_string(value)?
        );
        self.evaluate(tab_id, &expr, None).await
    }

    pub async fn wait_settle(&self, tab_id: &str, timeout_ms: u64) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.pump(Duration::from_millis(timeout_ms.min(30_000))).await;
        Ok(json!({ "ok": true, "tabId": tab_id }))
    }

    pub async fn list_links(&self, tab_id: &str, limit: usize) -> Result<Value> {
        let expr = format!(
            r#"Array.from(document.querySelectorAll('a[href]')).slice(0, {limit}).map(a => ({{ text: (a.innerText||'').trim(), href: a.href }}))"#
        );
        self.evaluate(tab_id, &expr, None).await
    }

    pub async fn list_images(&self, tab_id: &str, limit: usize) -> Result<Value> {
        let expr = format!(
            r#"Array.from(document.querySelectorAll('img[src]')).slice(0, {limit}).map(i => ({{ alt: i.alt || '', src: i.src, width: i.naturalWidth, height: i.naturalHeight }}))"#
        );
        self.evaluate(tab_id, &expr, None).await
    }

    pub async fn table_rows(&self, tab_id: &str, table_index: usize, limit: usize) -> Result<Value> {
        let expr = format!(
            r#"(() => {{
                const t = document.querySelectorAll('table')[{table_index}];
                if (!t) return [];
                return Array.from(t.querySelectorAll('tr')).slice(0, {limit}).map(r => Array.from(r.querySelectorAll('th,td')).map(c => c.innerText.trim()));
            }})()"#
        );
        self.evaluate(tab_id, &expr, None).await
    }

    pub async fn upload_files(&self, tab_id: &str, files: &[String]) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.set_intercept_file_chooser(true)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|f| self.config.uploads_dir().join(f))
            .collect();
        let chooser = page
            .wait_for_file_chooser(Duration::from_secs(10))
            .await
            .map_err(|e| anyhow!("file chooser timeout: {e}"))?;
        chooser.set_files(&paths).await.map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "uploaded": paths.len() }))
    }

    pub async fn export_storage_state(&self, user_id: &str, tab_id: &str) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let cookies = page.cookies().await.map_err(|e| anyhow!("{e}"))?;
        let state = json!({ "cookies": cookies, "origins": [] });
        if self.config.plugins.persistence {
            let mode = self.state.lock().await.active_mode;
            let _ = self.store.upsert_session(user_id, mode, &cookies, &json!({}));
        }
        self.plugins
            .emit("session:storage:export", json!({ "userId": user_id }))
            .await;
        Ok(state)
    }

    /// B2 fix: normalizes cookies for Firefox Juggler (`expires <= 0` omitted, >400d clamped,
    /// `url` parsed to `domain`/`path`, `SameSite=None` forces `secure=true`) and verifies
    /// how many cookies actually landed in the browser jar.
    pub async fn import_cookies_json(
        &self,
        user_id: &str,
        tab_id: &str,
        cookies: &[Value],
    ) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let normalized = normalize_cookies_for_firefox(cookies);
        page.set_cookies(&normalized)
            .await
            .map_err(|e| anyhow!("Browser.setCookies failed: {e}"))?;

        let jar_after = page.cookies().await.unwrap_or_default();
        let verified_count = normalized
            .iter()
            .filter(|c| {
                let name = c.get("name").and_then(Value::as_str);
                jar_after
                    .iter()
                    .any(|j| j.get("name").and_then(Value::as_str) == name)
            })
            .count();

        if verified_count < normalized.len() {
            self.diagnostics.warn(
                "cookies",
                "Some imported cookies were not visible in Browser.getCookies after setCookies",
                json!({
                    "requested": normalized.len(),
                    "verifiedInJar": verified_count,
                    "userId": user_id
                }),
            );
        }

        if self.config.plugins.persistence {
            let mode = self.state.lock().await.active_mode;
            let _ = self
                .store
                .upsert_session(user_id, mode, &normalized, &json!({}));
        }
        self.plugins
            .emit(
                "session:cookies:import",
                json!({ "userId": user_id, "count": normalized.len(), "verifiedInJar": verified_count }),
            )
            .await;

        Ok(json!({
            "ok": true,
            "imported": normalized.len(),
            "verifiedInJar": verified_count
        }))
    }

    pub async fn import_local_storage(&self, tab_id: &str, origin: &str, entries: &Value) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let pairs: BTreeMap<String, String> = entries
            .as_object()
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        page.set_local_storage(&pairs)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "origin": origin, "count": pairs.len() }))
    }

    pub async fn diagnostics_report(&self, tail: usize) -> Value {
        let st = serde_json::to_value(self.status().await).unwrap_or_else(|_| json!({}));
        self.diagnostics
            .build_report(self.config.loaded_from.as_deref(), &st, tail)
    }

    pub async fn diagnostics_markdown(&self, tail: usize) -> String {
        let st = serde_json::to_value(self.status().await).unwrap_or_else(|_| json!({}));
        self.diagnostics
            .build_markdown_report(self.config.loaded_from.as_deref(), &st, tail)
    }

    pub async fn shutdown(&self) {
        let mut guard = self.state.lock().await;
        guard.tabs.clear();
        if let Some(mut b) = guard.browser.take() {
            let _ = b.close().await;
        }
        if let Some(job) = guard.job.as_ref() {
            job.terminate_all();
        }
        guard.job = BrowserJobObject::new();
        drop(guard);
        self.diagnostics
            .info("lifecycle", "Engine shut down cleanly", json!({}));
    }
}

/// Normalizes Playwright/Netscape cookie objects for Firefox's Juggler `Browser.setCookies`:
/// - Drops `expires <= 0` (Playwright's `-1` session sentinel causes Firefox to silently drop cookies).
/// - Clamps `expires` above 399 days (Firefox caps cookie lifetime at 400 days and drops far-future values).
/// - Extracts `domain`, `path`, and `secure` from `url` when `domain` is omitted.
/// - Forces `secure: true` when `sameSite` is `"None"`.
pub fn normalize_cookies_for_firefox(cookies: &[Value]) -> Vec<Value> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let max_expiry = now + MAX_FIREFOX_COOKIE_DAYS * 86_400;

    let mut out = Vec::with_capacity(cookies.len());
    for raw in cookies {
        let Some(obj) = raw.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let value = obj.get("value").and_then(Value::as_str).unwrap_or("");

        let mut domain = obj
            .get("domain")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let mut secure = obj.get("secure").and_then(Value::as_bool).unwrap_or(false);

        if domain.is_none() {
            if let Some(url_str) = obj.get("url").and_then(Value::as_str) {
                if let Ok(parsed) = Url::parse(url_str) {
                    if let Some(host) = parsed.host_str() {
                        domain = Some(host.to_string());
                    }
                    if path.is_none() {
                        let p = parsed.path();
                        path = Some(if p.is_empty() { "/".to_string() } else { p.to_string() });
                    }
                    if parsed.scheme() == "https" {
                        secure = true;
                    }
                }
            }
        }

        let Some(domain_val) = domain else {
            continue;
        };

        let same_site = obj.get("sameSite").and_then(Value::as_str);
        if matches!(same_site, Some("None") | Some("none")) {
            secure = true;
        }

        let mut clean = serde_json::Map::new();
        clean.insert("name".to_string(), json!(name));
        clean.insert("value".to_string(), json!(value));
        clean.insert("domain".to_string(), json!(domain_val));
        clean.insert(
            "path".to_string(),
            json!(path.unwrap_or_else(|| "/".to_string())),
        );
        clean.insert("secure".to_string(), json!(secure));
        if let Some(http_only) = obj.get("httpOnly").and_then(Value::as_bool) {
            clean.insert("httpOnly".to_string(), json!(http_only));
        }
        if let Some(ss) = same_site {
            clean.insert("sameSite".to_string(), json!(ss));
        }

        if let Some(exp) = obj.get("expires").and_then(Value::as_f64) {
            if exp.is_finite() && exp > 0.0 {
                let clamped = (exp as u64).min(max_expiry);
                clean.insert("expires".to_string(), json!(clamped));
            }
            // Note: expires <= 0 (e.g. -1) is intentionally omitted so Firefox treats it as a session cookie.
        }

        out.push(Value::Object(clean));
    }
    out
}

fn resolve_target_selector(ref_id: Option<&str>, selector: Option<&str>) -> Result<String> {
    if let Some(r) = ref_id {
        if !r.trim().is_empty() {
            return Ok(format!("[data-camofox-ref=\"{}\"]", r.trim()));
        }
    }
    if let Some(s) = selector {
        if !s.trim().is_empty() {
            return Ok(s.trim().to_string());
        }
    }
    Err(anyhow!("either `ref` or `selector` is required"))
}

async fn solve_cloudflare_send(page: Arc<JugglerPage>) {
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(async move {
                let _ = cloudflare::solve(&page, &CloudflareOptions::default()).await;
            });
        }
    })
    .await;
}
