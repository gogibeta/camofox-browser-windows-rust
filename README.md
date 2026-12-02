# camofox-browser-windows-rust (`camofox-win`)

A **Windows-only, low-RAM Rust rewrite** of [jo-inc/camofox-browser](https://github.com/jo-inc/camofox-browser) modeled on the single-binary architecture of [gogibeta/hyperresearch-rust](https://github.com/gogibeta/hyperresearch-rust).

It strips out Node.js, Playwright, Docker, Linux Xvfb/VNC, Fly.io cloud glue, and macOS UTM VM scripts—replacing the entire control plane with a single native `camofox.exe` binary that drives the Windows Camoufox C++ anti-detect browser directly over native Windows Juggler pipes (`PW_PIPE_READ` / `PW_PIPE_WRITE`) via [`camoufox-juggler`](https://docs.rs/camoufox-juggler).

---

## Why This Rewrite

- **Single Native Binary (`camofox.exe`):** Compiled with `tokio`, `axum`, bundled SQLite (`rusqlite` WAL), `rustls`, and `clap` (`opt-level = 3`, `lto = "thin"`, `strip = true`). Zero Node.js, zero npm, zero Playwright middleman.
- **~80% Lower Idle RAM:** Drops idle server footprint from ~40 MB (Node.js) to ~6–12 MB, with lazy browser launch and automatic idle teardown.
- **Fixes Upstream's Broken Windows RSS Cap:** Upstream `lib/resources.js` only reads Linux `/proc` and returns `null` on Windows. `camofox-win` uses native Win32 Job Objects (`CreateJobObjectW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) and `K32GetProcessMemoryInfo` + `CreateToolhelp32Snapshot` to enforce `BROWSER_RSS_RESTART_THRESHOLD_MB` across the entire Firefox process tree with zero zombie processes.
- **Unified AI Agent Control (32 Tools, Zero Drift):** One binary serves native stdio MCP (`camofox mcp`), HTTP REST / OpenClaw routes (`camofox serve`), and direct CLI commands (`camofox open` / `camofox fetch`).
- **Dual Headless & Headed (Visible Window) Modes on Windows:** Run silently in headless mode by default, launch with `--headed` (or `CAMOFOX_INTERACTIVE=on`), pass `"headless": false` per tab, or let your AI agent switch live via `camofox_set_mode` while SQLite preserves cookies and storage.
- **Two-Tier Fast TLS Lane + Stealth Escalation:** Static/JSON/macro pages fetch in ~15 MB RAM via Rust `reqwest` (`rustls`), automatically escalating to full Camoufox C++ only when JavaScript rendering or Cloudflare/anti-bot challenges are detected.
- **Native Windows Top-Tier Stealth:** Native Windows Camoufox achieved a 100% pass rate in the Nov 28, 2026 CamouBench run, paired here with `SupportedOs::Windows`, automatic GeoIP timezone/locale sync, humanized input, and built-in Cloudflare challenge solving (`camoufox_juggler::cloudflare::solve`).

---

## Architecture

```text
+-----------------------------------------------------------------------+
|                    camofox.exe (Single Rust Binary)                   |
|                                                                       |
|  [ Stdio MCP ]       [ Axum REST / OpenClaw ]       [ Direct CLI ]    |
|  camofox mcp          camofox serve :9377            camofox open     |
|        \                       |                       /              |
|         +----------------------+----------------------+               |
|                                v                                      |
|              Unified 32-Tool Dispatcher (src/tools.rs)                |
|             + 30-Event Plugin Bus (src/plugins.rs)                    |
|                /                               \                      |
|               v                                 v                     |
|    Fast TLS Lane (~15 MB)             BrowserEngine (src/engine.rs)   |
|    reqwest + rustls +                 - Win32 Job Object & RSS Cap    |
|    Cloudflare/JS detector             - Lean Gecko user.js prefs      |
|                                       - Headless <-> Headed handoff   |
|                                       - SQLite WAL (src/storage.rs)   |
+---------------------------------------------------+-------------------+
                                                    |
                                  Windows Juggler Pipe (PW_PIPE_READ/WRITE)
                                                    v
                                  +-----------------------------------+
                                  |  Camoufox C++ (Windows x86_64)    |
                                  |  Native Firefox Gecko Stealth     |
                                  +-----------------------------------+
```

### Module Map

| File | Responsibility |
| :--- | :--- |
| `src/main.rs` | Binary entry point (`serve`, `mcp`, `fetch`, `open`, `install`, `info`) |
| `src/config.rs` | `camofox.config.toml` + environment variable overrides (`CAMOFOX_INTERACTIVE`, `BROWSER_RSS_RESTART_THRESHOLD_MB`, `CAMOFOX_ACCESS_KEY`, etc.) |
| `src/engine.rs` | Camoufox + `camoufox-juggler` controller, lazy launch, idle teardown, lean `user.js` RAM prefs, live headless/headed toggle, `eN` ref snapshots, Cloudflare solver |
| `src/win32.rs` | Native Win32 Job Objects (`CreateJobObjectW`) & process-tree RSS measurement (`K32GetProcessMemoryInfo`) |
| `src/fast_lane.rs` | Lightweight Rust TLS fetcher (`reqwest` + `rustls`) with Cloudflare/Turnstile/JS-shell escalation detection |
| `src/storage.rs` | Bundled SQLite (WAL mode) session persistence for cookies, `localStorage`, and mode checkpoints |
| `src/plugins.rs` | 30-event lifecycle plugin bus, built-in Persistence & YouTube plugins, and external JSON-RPC subprocess hooks |
| `src/tools.rs` | Single source of truth for all 32 AI agent tools (31 upstream OpenClaw/MCP tools + `camofox_set_mode`) |
| `src/server.rs` | Axum HTTP REST API + OpenClaw routes + Bearer token auth middleware |
| `src/mcp.rs` | Native stdio JSON-RPC 2.0 MCP server (zero separate Node.js wrapper) |
| `src/macros.rs` | All 14 upstream search macros (`@google_search` through `@twitch_search`) |
| `src/cli.rs` | Clap CLI definitions (`--headless`, `--headed`, `--config`) |

---

## Installation & Build on Windows

### Prerequisites
- **Rust 1.80+** (`rustup` on Windows with MSVC or GNU toolchain)
- **Optional:** `yt-dlp.exe` on `PATH` for full YouTube caption/metadata extraction

### 1. Clone & Build Release Binary

```powershell
git clone https://github.com/gogibeta/camofox-browser-windows-rust.git
cd camofox-browser-windows-rust
cargo build --release
# Output: target\release\camofox.exe
```

### 2. Download the Windows Camoufox Engine Binary

```powershell
.\target\release\camofox.exe install
```

---

## AI Agent Integration

### OpenCode / Claude Code / Cursor / Codex (Native Stdio MCP)

No background REST server is required for single-agent MCP usage—point your agent directly at `camofox.exe`:

```json
{
  "mcpServers": {
    "camofox": {
      "command": "C:\\path\\to\\camofox.exe",
      "args": ["mcp"]
    }
  }
}
```

- Start in visible window mode by default: `"args": ["--headed", "mcp"]`
- Let your agent toggle visibility mid-task at any time by calling **`camofox_set_mode`** with `{"mode": "headed"}` or `{"mode": "headless"}` (cookies and open URLs are checkpointed in SQLite and restored automatically).

### HTTP REST API & OpenClaw Server

```powershell
# Headless (default, port 9377)
.\camofox.exe serve

# Headed (visible native Windows browser window)
.\camofox.exe serve --headed --port 9377
```

Quick REST examples:

```powershell
# Health check
curl http://127.0.0.1:9377/health

# Open a tab in headed mode
curl -X POST http://127.0.0.1:9377/tabs -H "Content-Type: application/json" -d "{\"url\":\"https://example.com\",\"headless\":false}"

# Switch live between headless and headed
curl -X POST http://127.0.0.1:9377/mode -H "Content-Type: application/json" -d "{\"userId\":\"default\",\"mode\":\"headed\"}"

# Fast TLS Lane fetch (no browser launch, ~15 MB RAM)
curl -X POST http://127.0.0.1:9377/fast-fetch -H "Content-Type: application/json" -d "{\"url\":\"@wikipedia_search\",\"query\":\"Rust\"}"
```

### Direct CLI

```powershell
# Inspect active configuration, plugins, macros, and 32 tools
.\camofox.exe info

# Fast TLS fetch
.\camofox.exe fetch @reddit_subreddit --query rust

# Open in Camoufox and dump compact accessibility snapshot with eN refs
.\camofox.exe --headed open https://example.com
```

---

## All 32 AI Agent Tools

| Category | Tools |
| :--- | :--- |
| **Tabs & Visibility** | `camofox_create_tab`, `camofox_set_mode`, `camofox_list_tabs`, `camofox_activate`, `camofox_close_tab`, `camofox_viewport` |
| **Navigation** | `camofox_navigate`, `camofox_back`, `camofox_forward`, `camofox_refresh`, `camofox_wait` |
| **Snapshots & Extraction** | `camofox_snapshot`, `camofox_actionables`, `camofox_ax`, `camofox_extract`, `camofox_links`, `camofox_images`, `camofox_table_rows`, `camofox_screenshot` |
| **Interaction** | `camofox_click`, `camofox_type`, `camofox_press`, `camofox_select`, `camofox_scroll`, `camofox_mouse_wheel`, `camofox_drag`, `camofox_upload` |
| **Scripting & Session State** | `camofox_evaluate`, `camofox_init_script`, `camofox_export_storage_state`, `camofox_import_cookies`, `camofox_import_local_storage` |

## Supported Search Macros (14)

`@google_search`, `@youtube_search`, `@amazon_search`, `@reddit_search`, `@reddit_subreddit`, `@wikipedia_search`, `@twitter_search`, `@yelp_search`, `@spotify_search`, `@netflix_search`, `@linkedin_search`, `@instagram_search`, `@tiktok_search`, `@twitch_search`.

---

## Configuration (`camofox.config.toml`)

```toml
host = "127.0.0.1"
port = 9377
default_mode = "headless"          # "headless" or "headed"
idle_shutdown_secs = 180           # Tear down Camoufox when idle
browser_rss_restart_threshold_mb = 450
enable_fast_lane = true
headless_block_media = true
headless_block_images = false
geoip_auto = true
humanize_input = true
max_content_processes = 2

[plugins]
persistence = true
youtube = true
```

Environment overrides: `CAMOFOX_PORT`, `CAMOFOX_INTERACTIVE`, `BROWSER_RSS_RESTART_THRESHOLD_MB`, `CAMOFOX_ACCESS_KEY`, `CAMOFOX_API_KEY`, `CAMOFOX_PROXY`, `CAMOUFOX_EXECUTABLE`.

---

## Testing

```powershell
cargo test
```

## License

MIT

---

## Auto Log Debugger (`camofox debug`)

`camofox-win` automatically writes structured, secret-redacted JSONL logs to `%LOCALAPPDATA%\camofox-win\logs\camofox.jsonl` (auto-rotated at 5 MB).

Whenever you hit an issue on Windows, run:

```powershell
.\camofox.exe debug
```

It prints a single paste-ready Markdown diagnostic bundle containing your binary version, resolved config path, active engine status, stale `parent.lock` detection, automatic root-cause hints, and the last 80 structured events. AI agents can also call the `camofox_diagnostics` MCP tool or `GET /diagnostics` directly.

## Shared Single-Engine MCP Mode (`--proxy`)

To avoid spawning multiple browser engines across OpenCode/Cline sessions, run one background server (`camofox.exe serve`) and point MCP clients at it:

```json
{
  "mcpServers": {
    "camofox": {
      "command": "C:\\Users\\<you>\\.local\\bin\\camofox.exe",
      "args": ["mcp", "--proxy", "http://127.0.0.1:9377"]
    }
  }
}
```

## Changelog — v0.2.0 (Windows 11 Field Fixes)

- **B1 (Headed Mode Juggler Pipe):** Vendored `camoufox-juggler` to pass `-wait-for-browser`, `-foreground` (and `-silent` only in headless mode), export inheritable `PW_PIPE_READ` / `PW_PIPE_WRITE` + `MOZ_NO_REMOTE=1`, and tolerate Windows launcher exit code 0 while waiting for pipe readiness.
- **B2 (Cookie Import & Restore):** Added `normalize_cookies_for_firefox()` (omits `expires <= 0`, clamps expiry to 399 days, parses `url` into `domain`/`path`, forces `secure: true` for `SameSite=None`) and verifies imported cookies against `Browser.getCookies`.
- **B3 (Real Tabs in Same Window):** Added `browser.link.open_newwindow = 3` and `JugglerBrowser::new_tab_in_window()` so additional tabs open inside the existing Firefox window by default (opt-in `newWindow: true` for separate windows).
- **B4 (Leaked Processes & Stale `parent.lock`):** Auto-cleans stale `parent.lock` before launch and terminates the Win32 Job Object tree on any failed launch.
- **B5 & B11 (Shared MCP Proxy & Clean EOF Exit):** Added `camofox mcp --proxy http://127.0.0.1:9377` and clean shutdown on stdin EOF.
- **B6 (Config Discovery Order):** Searches `--config` → `%LOCALAPPDATA%\camofox-win\camofox.config.toml` → `<exe_dir>\camofox.config.toml` → `./camofox.config.toml`.
- **B7 (Install Verification):** Added `camofox install --force` with binary size (MB) and SHA-256 verification.
- **B8 (Shutdown, Prewarm & Auto-Recovery):** Added `camofox_shutdown`, `camofox_prewarm`, `/shutdown`, `/prewarm`, and automatic relaunch when a browser pipe dies.
- **B10 (Snapshot Token Control):** Added `maxChars` and `lang` filter to `camofox_snapshot` and `GET /tabs/:tab_id/snapshot`.
- **B12 (Friendly JSON Errors):** Custom `AppJson<T>` extractor returns clear 400 errors with camelCase field hints.
- **Auto Log Debugger:** Added `src/diagnostics.rs`, `camofox debug`, `camofox_diagnostics`, and `GET /diagnostics`.
