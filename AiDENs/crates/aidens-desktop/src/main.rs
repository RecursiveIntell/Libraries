//! `aidens-desktop`: serve the desktop app for one workspace on loopback and
//! print the address to open.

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
