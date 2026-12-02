use anyhow::Result;
use clap::Parser;
use serde_json::json;
use sha2::{Digest, Sha256};

use camofox_win::cli::{Cli, Commands};
use camofox_win::config::{AppConfig, BrowserMode};
use camofox_win::engine::BrowserEngine;
use camofox_win::macros::SUPPORTED_MACROS;
use camofox_win::mcp::{run_stdio_mcp, run_stdio_mcp_proxy};
use camofox_win::plugins::LIFECYCLE_EVENTS;
use camofox_win::server::build_router;
use camofox_win::tools::tool_definitions;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if !matches!(cli.command, Commands::Mcp { .. }) {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "camofox_win=info".into()),
            )
            .with_writer(std::io::stderr)
            .init();
    }

    let mut cfg = AppConfig::load(cli.config.as_deref())?;
    if cli.headed {
        cfg.default_mode = BrowserMode::Headed;
    } else if cli.headless {
        cfg.default_mode = BrowserMode::Headless;
    }

    match cli.command {
        Commands::Serve { host, port } => {
            if let Some(h) = host {
                cfg.host = h;
            }
            if let Some(p) = port {
                cfg.port = p;
            }
            let addr = format!("{}:{}", cfg.host, cfg.port);
            let engine = BrowserEngine::new(cfg)?;
            let app = build_router(engine.clone());
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!(
                "camofox-win v{} listening on http://{addr} (mode: {:?}, rss_cap: {} MB)",
                env!("CARGO_PKG_VERSION"),
                engine.config.default_mode,
                engine.config.browser_rss_restart_threshold_mb
            );
            engine
                .plugins
                .emit("server:started", json!({ "addr": addr }))
                .await;

            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    engine.shutdown().await;
                })
                .await?;
        }
        Commands::Mcp { proxy } => {
            if let Some(url) = proxy {
                run_stdio_mcp_proxy(&url, cfg.access_key).await?;
            } else {
                let engine = BrowserEngine::new(cfg)?;
                run_stdio_mcp(engine).await?;
            }
        }
        Commands::Fetch { target, query } => {
            let engine = BrowserEngine::new(cfg)?;
            let out = engine.fast_fetch(&target, query.as_deref()).await?;
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Open {
            url,
            max_chars,
            lang,
        } => {
            let engine = BrowserEngine::new(cfg)?;
            let tab = engine
                .create_tab("cli", "default", &url, None, false, false)
                .await?;
            let snap = engine
                .snapshot_with_options(&tab.tab_id, max_chars, lang.as_deref())
                .await?;
            println!("{}", serde_json::to_string_pretty(&snap)?);
            engine.shutdown().await;
        }
        Commands::Install { force } => {
            let engine = BrowserEngine::new(cfg)?;
            if force {
                if let Some(cache_dir) = dirs::cache_dir() {
                    let cf = cache_dir.join("camoufox");
                    if cf.exists() {
                        println!("--force specified: removing {}", cf.display());
                        let _ = std::fs::remove_dir_all(&cf);
                    }
                }
            }
            println!("Ensuring Windows Camoufox browser binary is installed (this may download ~600-1000 MB on first run)...");
            let opts = engine.build_launch_options(BrowserMode::Headless, "install");
            let prepared = camoufox::prepare(&opts).await?;
            let exe = &prepared.executable_path;
            let meta = std::fs::metadata(exe)?;
            let bytes = std::fs::read(exe)?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let digest = hex::encode(hasher.finalize());
            println!("Camoufox ready at: {}", exe.display());
            println!("Binary size: {:.1} MB", meta.len() as f64 / (1024.0 * 1024.0));
            println!("SHA-256: {digest}");
        }
        Commands::Debug { tail, json: as_json } => {
            let engine = BrowserEngine::new(cfg)?;
            if as_json {
                let rep = engine.diagnostics_report(tail).await;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("{}", engine.diagnostics_markdown(tail).await);
            }
        }
        Commands::Info => {
            let engine = BrowserEngine::new(cfg)?;
            let summary = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "configLoadedFrom": engine.config.loaded_from.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "built-in defaults".to_string()),
                "logFile": engine.diagnostics.log_path(),
                "defaultMode": engine.config.default_mode,
                "toolsCount": tool_definitions().len(),
                "macrosCount": SUPPORTED_MACROS.len(),
                "lifecycleEventsCount": LIFECYCLE_EVENTS.len(),
                "plugins": engine.plugins.list_plugins()
            });
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
    }

    Ok(())
}
