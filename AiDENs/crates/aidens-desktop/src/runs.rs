//! Start an agent run in-process with the same function `aidens-cli agent
//! run` uses, so a desktop run writes the same run directory, run bundle and
//! receipts as a command-line run. There is no desktop-only provider route:
//! the Ollama route, the probe receipt and the durable memory root are passed
//! through the CLI's `agent_run_with_options` (D-G2, D-G3, D-G5).

use crate::approvals::{approved_decisions, load_revocations};
use crate::workspace::DesktopWorkspaceV1;
use aidens_cli::{AgentOllamaRouteV1, AgentRunOptionsV1};
use aidens_contracts::{ApprovalDecisionV1, RecordIdMaterial};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use std::path::PathBuf;

/// The provider and memory route this desktop was started with. Explicit
/// config only: an empty route means the agent spec's own policy decides, and
/// a `local` agent with no Ollama route abstains (typed), never mocks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunRouteV1 {
    pub ollama: Option<AgentOllamaRouteV1>,
    pub memory_store_root: Option<String>,
}

/// What the operator asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequestV1 {
    pub agent_dir_name: String,
    pub task: String,
    pub permit_decision_ids: Vec<String>,
}

/// Where the run went and what the runner said.
#[derive(Debug, Clone)]
pub struct StartedRunV1 {
    pub run_dir_name: String,
    pub run_dir: PathBuf,
    pub cli_summary: String,
}

/// Name for a new run directory: the UTC start time (so names sort
/// chronologically) and a short content digest of the request. This is an
/// output location, not a material record ID; the run's material IDs come
/// from the runner.
pub fn run_dir_name(request: &RunRequestV1, started_at: DateTime<Utc>) -> String {
    let digest = RecordIdMaterial::new("desktop-run-request")
        .part(&request.agent_dir_name)
        .part(&request.task)
        .parts(&request.permit_decision_ids)
        .id();
    let hex = digest
        .as_str()
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .chars()
        .take(12)
        .collect::<String>();
    format!("{}-{hex}", started_at.format("%Y%m%dT%H%M%SZ"))
}

/// Validate the request and gather the permits it names. Runs on the calling
/// thread; it reads only.
pub fn prepare_run(
    workspace: &DesktopWorkspaceV1,
    request: &RunRequestV1,
) -> Result<(PathBuf, Vec<ApprovalDecisionV1>)> {
    if request.task.trim().is_empty() {
        bail!("a run needs a task");
    }
    let agent_dir = workspace.agent_dir(&request.agent_dir_name)?;
    let spec_path = agent_dir.join("agent.json");
    if !spec_path.is_file() {
        bail!("no agent.json in agents/{}", request.agent_dir_name);
    }
    let permits = approved_decisions(workspace, &request.permit_decision_ids)?;
    Ok((spec_path, permits))
}

/// Start the run and wait for it. The runner builds its own Tokio runtime,
/// so it runs on a plain thread, never on an async worker.
pub fn start_run_blocking(
    workspace: &DesktopWorkspaceV1,
    request: &RunRequestV1,
    route: &RunRouteV1,
    started_at: DateTime<Utc>,
) -> Result<StartedRunV1> {
    let (spec_path, permits) = prepare_run(workspace, request)?;
    let revocations = load_revocations(workspace)?;
    let run_dir_name = run_dir_name(request, started_at);
    let run_dir = workspace.run_dir(&run_dir_name)?;
    if run_dir.exists() {
        bail!("run directory {run_dir_name} already exists");
    }
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed to create {}", run_dir.display()))?;
    let task_path = run_dir.join("task.md");
    std::fs::write(&task_path, &request.task)
        .with_context(|| format!("failed to write {}", task_path.display()))?;
    let permit_json = if permits.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&permits).context("failed to encode permits")?)
    };
    let cli_summary = aidens_cli::agent_run_with_options(
        &spec_path.display().to_string(),
        &task_path.display().to_string(),
        &run_dir.display().to_string(),
        AgentRunOptionsV1 {
            sandbox_root: None,
            permit_json,
            mock_response: None,
            memory_store_root: route.memory_store_root.clone(),
            ollama: route.ollama.clone(),
            revocations,
        },
    )?;
    Ok(StartedRunV1 {
        run_dir_name,
        run_dir,
        cli_summary,
    })
}

/// Async wrapper: runs [`start_run_blocking`] on its own OS thread.
pub async fn start_run(
    workspace: DesktopWorkspaceV1,
    request: RunRequestV1,
    route: RunRouteV1,
) -> Result<StartedRunV1> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("aidens-desktop-run".into())
        .spawn(move || {
            let result = start_run_blocking(&workspace, &request, &route, Utc::now());
            let _sent = sender.send(result);
        })
        .context("failed to start the run thread")?;
    receiver
        .await
        .map_err(|_| anyhow!("the run thread stopped without a result"))?
}

/// Create an agent from the `local-coding` template, as `aidens-cli agent new`.
pub fn new_agent_from_template(workspace: &DesktopWorkspaceV1, name: &str) -> Result<String> {
    let dir = workspace.agent_dir(name)?;
    aidens_cli::agent_new_command("local-coding", &dir.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_dir_names_sort_by_time_and_differ_by_request() {
        let request = RunRequestV1 {
            agent_dir_name: "local-coding".into(),
            task: "apply the patch".into(),
            permit_decision_ids: Vec::new(),
        };
        let t1 = DateTime::parse_from_rfc3339("2026-12-18T10:00:00Z")
            .map(|t| t.with_timezone(&Utc))
            .unwrap_or_default();
        let t2 = t1 + chrono::Duration::seconds(5);
        let a = run_dir_name(&request, t1);
        let b = run_dir_name(&request, t2);
        assert!(a < b);
        assert!(a.starts_with("20261218T100000Z-"));
        assert_eq!(a, run_dir_name(&request, t1));
        let mut other = request.clone();
        other.task = "list files".into();
        assert_ne!(run_dir_name(&other, t1), a);
        assert!(crate::workspace::DesktopWorkspaceV1::at("/tmp")
            .run_dir(&a)
            .is_ok());
    }
}
