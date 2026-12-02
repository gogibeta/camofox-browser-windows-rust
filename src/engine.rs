//! Camoufox + camoufox-juggler Windows-native browser controller.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use camoufox::builder::{HeadlessMode, LaunchOptions, ProxyConfig};
use camoufox_core::os::SupportedOs;
use camoufox_juggler::cloudflare::{self, CloudflareOptions};
use camoufox_juggler::{launch_with_juggler, JugglerBrowser, JugglerPage, Modifiers, MouseButton};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::config::{AppConfig, BrowserMode};
use crate::fast_lane::FastLaneClient;
use crate::macros::{is_fast_lane_macro, resolve_url_or_macro};
use crate::plugins::PluginBus;
use crate::storage::PersistenceStore;
use crate::win32::{measure_process_tree_rss, BrowserJobObject, ProcessTreeMemory};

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
    state: Arc<Mutex<RuntimeState>>,
}

impl BrowserEngine {
    pub fn new(config: AppConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        std::fs::create_dir_all(config.profiles_dir())?;
        std::fs::create_dir_all(config.uploads_dir())?;
        std::fs::create_dir_all(config.screenshots_dir())?;

        let store = PersistenceStore::open(&config.db_path())?;
        let plugins = PluginBus::new(config.plugins.clone());
        let fast_lane = FastLaneClient::new()?;
        let default_mode = config.default_mode;

        let engine = Self {
            config: Arc::new(config),
            store,
            plugins,
            fast_lane,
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

    pub fn build_launch_options(&self, mode: BrowserMode, user_id: &str) -> LaunchOptions {
        let mut prefs: BTreeMap<String, Value> = BTreeMap::new();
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

        let proxy = self.config.proxy_url.as_ref().map(|server| ProxyConfig {
            server: server.clone(),
            username: self.config.proxy_username.clone(),
            password: self.config.proxy_password.clone(),
            bypass: None,
        });

        let safe_user: String = user_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let profile_dir = self.config.profiles_dir().join(safe_user);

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
        }

        let opts = self.build_launch_options(target_mode, user_id);
        let browser = launch_with_juggler(&opts)
            .await
            .map_err(|e| anyhow!("failed to launch Camoufox via Juggler: {e}"))?;

        if let Some(pid) = browser.id() {
            if let Some(job) = guard.job.as_ref() {
                job.attach_pid(pid);
            }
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
            guard.active_mode = mode;
        }

        let mut restored_tabs = Vec::new();
        if !active_urls.is_empty() {
            self.ensure_browser(Some(mode), user_id).await?;
            for (_, url) in active_urls {
                if let Ok(tab) = self
                    .create_tab(user_id, "default", &url, Some(mode), false)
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

    pub async fn create_tab(
        &self,
        user_id: &str,
        session_key: &str,
        url_or_macro: &str,
        mode: Option<BrowserMode>,
        allow_fast_lane: bool,
    ) -> Result<TabInfo> {
        let resolved = resolve_url_or_macro(url_or_macro, None);
        let _ = (allow_fast_lane, is_fast_lane_macro(url_or_macro));

        self.ensure_browser(mode, user_id).await?;

        let page = {
            let mut guard = self.state.lock().await;
            guard.last_activity = Instant::now();
            let browser = guard
                .browser
                .as_ref()
                .ok_or_else(|| anyhow!("browser not initialized"))?;
            browser
                .new_page()
                .await
                .map_err(|e| anyhow!("failed to open new tab: {e}"))?
        };

        if self.config.plugins.persistence {
            if let Ok(Some(rec)) = self.store.load_session(user_id) {
                if let Ok(cookies) = serde_json::from_str::<Vec<Value>>(&rec.cookies_json) {
                    if !cookies.is_empty() {
                        let _ = page.set_cookies(&cookies).await;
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
                json!({ "userId": user_id, "tabId": tab_id, "url": final_url }),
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
        let page = self.get_page(tab_id).await?;
        let script = r#"(() => {
            const interactive = 'a,button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="tab"],[contenteditable="true"]';
            let idx = 1;
            const refs = [];
            for (const el of document.querySelectorAll(interactive)) {
                const rect = el.getBoundingClientRect();
                if (rect.width === 0 && rect.height === 0) continue;
                const ref = 'e' + (idx++);
                el.setAttribute('data-camofox-ref', ref);
                const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.placeholder || el.title || '').trim().slice(0, 120);
                refs.push({
                    ref,
                    tag: el.tagName.toLowerCase(),
                    role: el.getAttribute('role') || el.tagName.toLowerCase(),
                    label,
                    href: el.href || null
                });
            }
            const text = (document.body ? document.body.innerText : '').replace(/\s+/g, ' ').trim().slice(0, 12000);
            return { title: document.title, url: location.href, refCount: refs.length, refs, text };
        })()"#;
        let val = page
            .evaluate(script)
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
        page.mouse_down(from_x, from_y, MouseButton::Left, Modifiers(0), 1).await.map_err(|e| anyhow!("{e}"))?;
        let steps = 8;
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let cx = from_x + (to_x - from_x) * t;
            let cy = from_y + (to_y - from_y) * t;
            page.mouse_move(cx, cy).await.map_err(|e| anyhow!("{e}"))?;
        }
        page.mouse_up(to_x, to_y, MouseButton::Left, Modifiers(0), 1).await.map_err(|e| anyhow!("{e}"))?;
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

    pub async fn import_cookies_json(&self, user_id: &str, tab_id: &str, cookies: &[Value]) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        page.set_cookies(cookies).await.map_err(|e| anyhow!("{e}"))?;
        if self.config.plugins.persistence {
            let mode = self.state.lock().await.active_mode;
            let _ = self.store.upsert_session(user_id, mode, cookies, &json!({}));
        }
        self.plugins
            .emit(
                "session:cookies:import",
                json!({ "userId": user_id, "count": cookies.len() }),
            )
            .await;
        Ok(json!({ "ok": true, "imported": cookies.len() }))
    }

    pub async fn import_local_storage(&self, tab_id: &str, origin: &str, entries: &Value) -> Result<Value> {
        let page = self.get_page(tab_id).await?;
        let pairs: BTreeMap<String, String> = entries
            .as_object()
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        page.set_local_storage(&pairs)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        Ok(json!({ "ok": true, "origin": origin, "count": pairs.len() }))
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
    }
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

/// Runs `camoufox_juggler::cloudflare::solve` (which holds a `!Send` RNG across `.await`)
/// on a dedicated current-thread runtime so Axum/Tokio `Send` futures remain cleanly `Send`.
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
