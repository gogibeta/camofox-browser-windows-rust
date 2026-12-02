use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserMode {
    Headless,
    Headed,
}

impl Default for BrowserMode {
    fn default() -> Self {
        Self::Headless
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginsConfig {
    #[serde(default = "default_true")]
    pub persistence: bool,
    #[serde(default = "default_true")]
    pub youtube: bool,
    #[serde(default)]
    pub external: Vec<ExternalPluginConfig>,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            persistence: true,
            youtube: true,
            external: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub default_mode: BrowserMode,
    #[serde(default = "default_idle_secs")]
    pub idle_shutdown_secs: u64,
    #[serde(default = "default_new_page_timeout")]
    pub new_page_timeout_ms: u64,
    #[serde(default = "default_rss_cap")]
    pub browser_rss_restart_threshold_mb: u64,
    #[serde(default = "default_true")]
    pub enable_fast_lane: bool,
    #[serde(default = "default_true")]
    pub headless_block_media: bool,
    #[serde(default)]
    pub headless_block_images: bool,
    #[serde(default = "default_true")]
    pub geoip_auto: bool,
    #[serde(default = "default_true")]
    pub humanize_input: bool,
    #[serde(default = "default_content_procs")]
    pub max_content_processes: u32,
    #[serde(default)]
    pub access_key: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    #[serde(default)]
    pub proxy_password: Option<String>,
    #[serde(default)]
    pub executable_path: Option<PathBuf>,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default)]
    pub plugins: PluginsConfig,
    /// Tracks which config file path was actually loaded (not serialized to TOML).
    #[serde(skip)]
    pub loaded_from: Option<PathBuf>,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}
fn default_port() -> u16 {
    9377
}
fn default_idle_secs() -> u64 {
    120
}
fn default_new_page_timeout() -> u64 {
    15_000
}
fn default_rss_cap() -> u64 {
    450
}
fn default_true() -> bool {
    true
}
fn default_content_procs() -> u32 {
    2
}
fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("camofox-win")
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            default_mode: BrowserMode::Headless,
            idle_shutdown_secs: default_idle_secs(),
            new_page_timeout_ms: default_new_page_timeout(),
            browser_rss_restart_threshold_mb: default_rss_cap(),
            enable_fast_lane: true,
            headless_block_media: true,
            headless_block_images: false,
            geoip_auto: true,
            humanize_input: true,
            max_content_processes: default_content_procs(),
            access_key: None,
            api_key: None,
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
            executable_path: None,
            data_dir: default_data_dir(),
            plugins: PluginsConfig::default(),
            loaded_from: None,
        }
    }
}

impl AppConfig {
    /// B6 fix: Config search order:
    /// 1. Explicit `--config <path>`
    /// 2. `%LOCALAPPDATA%/camofox-win/camofox.config.toml`
    /// 3. `<exe_dir>/camofox.config.toml`
    /// 4. `./camofox.config.toml` (current working directory)
    /// 5. Built-in defaults
    pub fn discover_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
        if let Some(p) = explicit {
            return Some(p.to_path_buf());
        }
        let local_app = default_data_dir().join("camofox.config.toml");
        if local_app.exists() {
            return Some(local_app);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let beside_exe = dir.join("camofox.config.toml");
                if beside_exe.exists() {
                    return Some(beside_exe);
                }
            }
        }
        let cwd = PathBuf::from("camofox.config.toml");
        if cwd.exists() {
            return Some(cwd);
        }
        None
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let discovered = Self::discover_config_path(path);
        let mut cfg = if let Some(p) = discovered {
            let raw = std::fs::read_to_string(&p)
                .with_context(|| format!("failed to read config file {}", p.display()))?;
            let mut parsed: Self = toml::from_str(&raw)
                .with_context(|| format!("failed to parse TOML config {}", p.display()))?;
            parsed.loaded_from = Some(p);
            parsed
        } else {
            Self::default()
        };

        cfg.apply_env_overrides();
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(port) = std::env::var("CAMOFOX_PORT") {
            if let Ok(p) = port.parse::<u16>() {
                self.port = p;
            }
        }
        if let Ok(interactive) = std::env::var("CAMOFOX_INTERACTIVE") {
            let v = interactive.to_ascii_lowercase();
            if matches!(v.as_str(), "1" | "true" | "on" | "yes" | "headed") {
                self.default_mode = BrowserMode::Headed;
            } else if matches!(v.as_str(), "0" | "false" | "off" | "no" | "headless") {
                self.default_mode = BrowserMode::Headless;
            }
        }
        if let Ok(rss) = std::env::var("BROWSER_RSS_RESTART_THRESHOLD_MB") {
            if let Ok(mb) = rss.parse::<u64>() {
                self.browser_rss_restart_threshold_mb = mb;
            }
        }
        if let Ok(k) = std::env::var("CAMOFOX_ACCESS_KEY") {
            if !k.trim().is_empty() {
                self.access_key = Some(k);
            }
        }
        if let Ok(k) = std::env::var("CAMOFOX_API_KEY") {
            if !k.trim().is_empty() {
                self.api_key = Some(k);
            }
        }
        if let Ok(exe) = std::env::var("CAMOUFOX_EXECUTABLE")
            .or_else(|_| std::env::var("CAMOUFOX_EXECUTABLE_PATH"))
        {
            if !exe.trim().is_empty() {
                self.executable_path = Some(PathBuf::from(exe));
            }
        }
        if let Ok(proxy) = std::env::var("CAMOFOX_PROXY") {
            if !proxy.trim().is_empty() {
                self.proxy_url = Some(proxy);
            }
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("camofox.db")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.data_dir.join("profiles")
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.data_dir.join("uploads")
    }

    pub fn screenshots_dir(&self) -> PathBuf {
        self.data_dir.join("screenshots")
    }
}
