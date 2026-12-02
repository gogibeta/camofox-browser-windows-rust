use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "camofox",
    version,
    about = "Windows-only Rust anti-detect browser controller for AI agents (headless & headed)"
)]
pub struct Cli {
    /// Optional path to camofox.config.toml
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Force headed mode (visible native Windows Firefox window)
    #[arg(long, global = true, conflicts_with = "headless")]
    pub headed: bool,

    /// Force headless mode (silent background execution)
    #[arg(long, global = true, conflicts_with = "headed")]
    pub headless: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Start the local HTTP REST API & OpenClaw-compatible server (default port 9377)
    Serve {
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
    },
    /// Start the native stdio JSON-RPC 2.0 MCP server for OpenCode / Claude Code / Codex / Cursor
    Mcp,
    /// Fetch a URL or @macro using the lightweight Rust TLS Fast Lane (~15 MB RAM)
    Fetch {
        target: String,
        #[arg(long)]
        query: Option<String>,
    },
    /// Open a URL in Camoufox and print a compact accessibility snapshot with eN refs
    Open { url: String },
    /// Download/verify the Windows Camoufox browser binary
    Install,
    /// Print supported macros, plugins, and 32 AI agent tools
    Info,
}
