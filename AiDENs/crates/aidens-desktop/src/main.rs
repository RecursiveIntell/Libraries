//! `aidens-desktop`: serve the desktop app for one workspace on loopback and
//! print the address to open.

use aidens_cli::AgentOllamaRouteV1;
use aidens_desktop::runs::RunRouteV1;
use aidens_desktop::{random_token, router, DesktopConfigV1, DesktopWorkspaceV1, QueueLocationV1};
use anyhow::{Context, Result};
use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "aidens-desktop",
    about = "Local desktop app for an AiDENs workspace"
)]
struct Args {
    /// Workspace directory (runs/, agents/, schedules/, approvals/, queue/).
    #[arg(long, default_value = "aidens-workspace")]
    workspace: PathBuf,
    /// Address to listen on. Keep the default loopback address unless you
    /// mean to reach the app from another device (for example a Tailscale
    /// address); the session token is still required there.
    #[arg(long, default_value = "127.0.0.1:7878")]
    bind: SocketAddr,
    /// Extra host names the Host header may carry, such as a Tailscale
    /// MagicDNS name with its port (`laptop.tailnet.ts.net:7878`).
    #[arg(long = "allow-host")]
    allow_hosts: Vec<String>,
    /// Queue root, exactly as passed to `aidens-cli daemon --root`
    /// (default: <workspace>/queue).
    #[arg(long)]
    queue_root: Option<String>,
    #[arg(long, default_value = "default")]
    queue_name: String,
    #[arg(long, default_value = "daemon")]
    queue_owner: String,
    /// Name recorded as `decided_by` and `granted_by` on decisions
    /// (default: $USER).
    #[arg(long)]
    operator: Option<String>,
    /// Open the address with xdg-open after starting.
    #[arg(long)]
    open: bool,
    /// Local Ollama model for runs from this app (explicit; no default).
    /// Requires --ollama-base-url. Without it a `local` agent abstains.
    #[arg(long, requires = "ollama_base_url")]
    ollama_model: Option<String>,
    /// Ollama base URL, e.g. http://127.0.0.1:11434.
    #[arg(long, requires = "ollama_model")]
    ollama_base_url: Option<String>,
    /// Native tool-calling probe receipt (JSON) for --ollama-model.
    #[arg(long, requires = "ollama_model")]
    probe_receipt: Option<String>,
    /// Durable AiDENs memory root for runs (never the canonical operator DB).
    #[arg(long)]
    memory_store_root: Option<String>,
    /// TTL, in seconds, for permits approved from this app (default 900).
    #[arg(long, default_value_t = 900)]
    permit_ttl_seconds: i64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let mut workspace = DesktopWorkspaceV1::at(&args.workspace);
    if let Some(root) = args.queue_root {
        workspace = workspace.with_queue(QueueLocationV1 {
            root,
            name: args.queue_name,
            owner: args.queue_owner,
        });
    }
    workspace.ensure_dirs()?;
    let operator = args
        .operator
        .or_else(|| std::env::var("USER").ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "operator".to_string());

    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("failed to listen on {}", args.bind))?;
    let local = listener.local_addr()?;
    let mut allowed_hosts = vec![local.to_string()];
    if local.ip().is_loopback() {
        allowed_hosts.push(format!("localhost:{}", local.port()));
    } else {
        eprintln!(
            "aidens-desktop: listening on {local}, not loopback. Anyone who can reach this \
             address and has the session address below can approve permits."
        );
    }
    allowed_hosts.extend(args.allow_hosts);

    let session_token = random_token()?;
    let config = DesktopConfigV1 {
        workspace,
        operator,
        allowed_hosts,
        form_token: random_token()?,
        session_token: session_token.clone(),
        run_route: RunRouteV1 {
            ollama: args
                .ollama_model
                .zip(args.ollama_base_url)
                .map(|(model, base_url)| AgentOllamaRouteV1 {
                    model,
                    base_url,
                    probe_receipt: args.probe_receipt.clone(),
                }),
            memory_store_root: args.memory_store_root.clone(),
        },
        permit_ttl_seconds: args.permit_ttl_seconds,
    };
    let url = format!("http://{local}/?token={session_token}");
    println!("aidens-desktop: workspace {}", args.workspace.display());
    println!("aidens-desktop: open {url}");
    if args.open {
        if let Err(error) = std::process::Command::new("xdg-open").arg(&url).spawn() {
            eprintln!("aidens-desktop: could not run xdg-open: {error}");
        }
    }
    axum::serve(listener, router(config))
        .await
        .context("server stopped")
}
