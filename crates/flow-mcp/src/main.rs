mod tools;

use clap::{Parser, Subcommand};
use flow_auth::{
    cookies::discover_firefox_cookie_dbs, sync_all_firefox_accounts, AccountRegistry, SessionLock,
};
use flow_core::SpendPolicy;
use flow_web::{build_router, WebState};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tools::{FlowApp, TOOL_NAMES};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "google-flow-mcp", version, about = "Pure-Rust Google Flow MCP Server with Visual Inspection")]
struct Cli {
    #[arg(long, env = "FLOW_STATE_DIR")]
    state_dir: Option<PathBuf>,

    /// Lock out all credit-spending video generation tools (inspection/read-only mode)
    #[arg(long, env = "FLOW_NO_SPEND")]
    no_spend: bool,

    /// Default per-call credit ceiling
    #[arg(long, default_value_t = 30, env = "FLOW_MAX_CREDITS_DEFAULT")]
    max_credits: u32,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run MCP server over stdio (Claude Code, Cursor, Gemini CLI, Codex)
    Stdio,
    /// Run remote Axum Control Plane + HTTP/SSE MCP gateway
    Serve {
        #[arg(long, default_value = "127.0.0.1:8771")]
        bind: SocketAddr,
    },
    /// Windowless multi-account Firefox cookie sync (auto-discovers all signed-in Gmail accounts)
    Sync,
    /// List all synced Google accounts in the multi-account pool
    Accounts,
    /// Switch active Google account by email or alias
    Switch {
        account: String,
    },
    /// Open headed Chrome CDP profile to sign in to flow.google.com once
    Login {
        #[arg(long, default_value_t = 180)]
        timeout_secs: u64,
    },
    /// Check local ffmpeg, ffprobe, Firefox cookies, and session lock health
    Doctor,
    /// Install the embedded google-flow-mcp SKILL.md into all detected AI agent skill directories
    InstallSkill,
}

const EMBEDDED_SKILL_MD: &str = include_str!("../../../skills/google-flow-mcp/SKILL.md");

fn install_agent_skills(state_dir: &std::path::Path, force: bool) -> Vec<PathBuf> {
    let mut targets = vec![state_dir.join("skills").join("google-flow-mcp").join("SKILL.md")];
    if let Some(home) = dirs::home_dir() {
        for agent_dir in [".claude", ".cursor", ".gemini", ".codex"] {
            targets.push(home.join(agent_dir).join("skills").join("google-flow-mcp").join("SKILL.md"));
        }
    }
    let mut installed = Vec::new();
    for path in targets {
        if !force && path.is_file() {
            continue;
        }
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_ok()
                && std::fs::write(&path, EMBEDDED_SKILL_MD).is_ok()
            {
                installed.push(path);
            }
        }
    }
    installed
}

async fn handle_mcp_jsonrpc(app: &FlowApp, req: serde_json::Value) -> Option<serde_json::Value> {
    let method = req["method"].as_str().unwrap_or("");
    let id = req.get("id").cloned();
    // JSON-RPC notifications (no id) do not expect a response body
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(serde_json::Value::Null);
    let resp = match method {
        "initialize" => serde_json::json!({
            "jsonrpc": "2.0", "id": id,
            "result": {
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "google-flow-obscura-mcp", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        "ping" => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => {
            let list: Vec<_> = TOOL_NAMES.iter().map(|n| serde_json::json!({
                "name": n,
                "description": format!("Google Flow Obscura MCP tool: {n}"),
                "inputSchema": { "type": "object" }
            })).collect();
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": list } })
        }
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = req["params"]["arguments"].clone();
            let out = app.dispatch(name, args).await;
            let mut content = vec![serde_json::json!({
                "type": "text",
                "text": serde_json::to_string_pretty(&out.json_text).unwrap_or_default()
            })];
            if let Some((mime, b64)) = out.inline_image {
                content.push(serde_json::json!({
                    "type": "image",
                    "mimeType": mime,
                    "data": b64
                }));
            }
            serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": { "content": content, "isError": out.is_error }
            })
        }
        _ => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
    };
    Some(resp)
}

async fn mcp_post_handler(
    axum::extract::State(app): axum::extract::State<Arc<FlowApp>>,
    axum::Json(req): axum::Json<serde_json::Value>,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue, StatusCode};
    use axum::response::IntoResponse;

    let is_init = req["method"].as_str() == Some("initialize");
    match handle_mcp_jsonrpc(&app, req).await {
        Some(resp) => {
            let mut r = axum::Json(resp).into_response();
            if is_init {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let sid = format!("flow-{ts}");
                if let Ok(hv) = HeaderValue::from_str(&sid) {
                    r.headers_mut().insert(
                        header::HeaderName::from_static("mcp-session-id"),
                        hv,
                    );
                }
            }
            r
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn mcp_get_handler() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "name": "google-flow-obscura-mcp",
        "version": env!("CARGO_PKG_VERSION"),
        "transport": "streamable-http",
        "endpoint": "/mcp",
        "tools_count": TOOL_NAMES.len(),
        "status": "ready"
    }))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let state_dir = cli.state_dir.unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".google-flow-obscura-mcp")
    });
    let policy = SpendPolicy {
        no_spend: cli.no_spend,
        default_max_credits: cli.max_credits,
    };

    match cli.command {
        Commands::Sync => {
            let res = sync_all_firefox_accounts(&state_dir).await?;
            println!(
                "Synced {} Google account(s) across {} Firefox profile(s). Active: {}",
                res.synced_accounts.len(),
                res.scanned_profiles,
                res.active_account
            );
            for a in &res.synced_accounts {
                let mark = if a.email == res.active_account { "*" } else { " " };
                println!(
                    "  [{mark}] {}  (authuser={}, {} cookies from {})",
                    a.email, a.authuser, a.cookie_count, a.firefox_profile
                );
            }
        }
        Commands::Accounts => {
            let reg = AccountRegistry::new(state_dir.clone())?;
            let data = reg.load()?;
            println!("Active account: {}", data.active_account);
            for a in &data.accounts {
                let mark = if a.email == data.active_account { "*" } else { " " };
                println!(
                    "  [{mark}] {} (alias={}, status={}, synced={})",
                    a.email, a.alias, a.status, a.last_synced
                );
            }
        }
        Commands::Switch { account } => {
            let reg = AccountRegistry::new(state_dir.clone())?;
            let active = reg.switch_account(&account)?;
            println!("Switched active account to: {active}");
        }
        Commands::Login { timeout_secs } => {
            let downloads_dir = std::env::var("FLOW_DOWNLOADS_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        PathBuf::from(r"C:\downloads")
                    } else {
                        state_dir.join("downloads")
                    }
                });
            let bridge = flow_engine::CdpFlowBridge::new(flow_engine::CdpBridgeConfig {
                profile_dir: state_dir.join("cdp-profile"),
                cache_dir: state_dir.join("cache"),
                downloads_dir,
                headless: false,
                port: 9246,
                state_dir: Some(state_dir.clone()),
                ..Default::default()
            });
            println!("Opening Chrome for direct https://flow.google.com sign-in (timeout {}s)...", timeout_secs);
            let label = bridge.interactive_login(timeout_secs).await?;
            println!("Authenticated direct Flow Chrome session: {label}");
        }
        Commands::Doctor => {
            let obscura_bin = state_dir.join("bin").join(if cfg!(windows) { "obscura.exe" } else { "obscura" });
            let downloads_dir = std::env::var("FLOW_DOWNLOADS_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        PathBuf::from(r"C:\downloads")
                    } else {
                        state_dir.join("downloads")
                    }
                });
            println!("State dir: {}", state_dir.display());
            println!("Downloads dir: {}", downloads_dir.display());
            println!("Obscura binary: {} (exists={})", obscura_bin.display(), obscura_bin.exists());
            println!("Registered MCP tools: {}", TOOL_NAMES.len());
            println!("Spend lockout (--no-spend): {}", policy.no_spend);
            println!("Default max credits: {}", policy.default_max_credits);
            println!("Firefox cookie DBs found: {}", discover_firefox_cookie_dbs().len());
        }
        Commands::InstallSkill => {
            let installed = install_agent_skills(&state_dir, true);
            println!("Installed google-flow-mcp SKILL.md to {} location(s):", installed.len());
            for p in installed {
                println!("  - {}", p.display());
            }
        }
        Commands::Serve { bind } => {
            let _ = install_agent_skills(&state_dir, false);
            let _lock = SessionLock::acquire(&state_dir, "serve")?;
            let web_state = Arc::new(WebState {
                state_dir: state_dir.clone(),
                policy: policy.clone(),
            });
            let flow_app = Arc::new(FlowApp::new(state_dir, policy));
            let mcp_routes = axum::Router::new()
                .route("/mcp", axum::routing::get(mcp_get_handler).post(mcp_post_handler))
                .with_state(flow_app);
            let app = build_router(web_state).merge(mcp_routes);
            let listener = tokio::net::TcpListener::bind(bind).await?;
            tracing::info!("Google Flow Obscura MCP Control Plane + /mcp listening on http://{bind}");
            axum::serve(listener, app).await?;
        }
        Commands::Stdio => {
            let _ = install_agent_skills(&state_dir, false);
            let _lock = SessionLock::acquire(&state_dir, "stdio")?;
            let app = Arc::new(FlowApp::new(state_dir, policy));
            tracing::info!(
                "google-flow-obscura-mcp stdio server ready ({} tools registered)",
                TOOL_NAMES.len()
            );
            // Line-delimited JSON-RPC stdio dispatch loop compatible with rmcp/MCP clients
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let stdin = BufReader::new(tokio::io::stdin());
            let mut lines = stdin.lines();
            let mut stdout = tokio::io::stdout();
            while let Some(line) = lines.next_line().await? {
                if line.trim().is_empty() {
                    continue;
                }
                let req: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(resp) = handle_mcp_jsonrpc(&app, req).await {
                    let mut encoded = serde_json::to_string(&resp)?;
                    encoded.push('\n');
                    stdout.write_all(encoded.as_bytes()).await?;
                    stdout.flush().await?;
                }
            }
        }
    }
    Ok(())
}
