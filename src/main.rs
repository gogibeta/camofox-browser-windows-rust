use anyhow::Result;
use clap::Parser;
use serde_json::json;

use camofox_win::cli::{Cli, Commands};
use camofox_win::config::{AppConfig, BrowserMode};
use camofox_win::engine::BrowserEngine;
use camofox_win::macros::SUPPORTED_MACROS;
use camofox_win::mcp::run_stdio_mcp;
use camofox_win::plugins::LIFECYCLE_EVENTS;
use camofox_win::server::build_router;
use camofox_win::tools::tool_definitions;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if !matches!(cli.command, Commands::Mcp) {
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
                "camofox-win listening on http://{addr} (mode: {:?}, rss_cap: {} MB)",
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
        Commands::Mcp => {
            let engine = BrowserEngine::new(cfg)?;
            run_stdio_mcp(engine).await?;
        }
        Commands::Fetch { target, query } => {
            let engine = BrowserEngine::new(cfg)?;
            let out = engine.fast_fetch(&target, query.as_deref()).await?;
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Open { url } => {
            let engine = BrowserEngine::new(cfg)?;
            let tab = engine
                .create_tab("cli", "default", &url, None, false)
                .await?;
            let snap = engine.snapshot(&tab.tab_id).await?;
            println!("{}", serde_json::to_string_pretty(&snap)?);
            engine.shutdown().await;
        }
        Commands::Install => {
            println!("Ensuring Windows Camoufox browser binary is installed...");
            let opts = BrowserEngine::new(cfg)?.build_launch_options(BrowserMode::Headless, "install");
            let prepared = camoufox::prepare(&opts).await?;
            println!(
                "Camoufox ready at: {}",
                prepared.executable_path.display()
            );
        }
        Commands::Info => {
            let engine = BrowserEngine::new(cfg)?;
            let summary = json!({
                "version": env!("CARGO_PKG_VERSION"),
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
