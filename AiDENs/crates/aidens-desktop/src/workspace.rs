//! Reading a desktop workspace through the existing AiDENs stores.
//!
//! A workspace is a plain directory. Nothing here is a new store: run
//! directories are what `aidens-cli agent run --out` writes, the queue is the
//! daemon's durable queue log, schedules are `RecurringScheduleV1` JSON files
//! (the same JSON `aidens-cli daemon recurring --schedule` takes), and
//! approval decisions go to a `CanonicalEventLog` (hash-chained, append-only).

use aidens_contracts::{AgentSpecV1, AiDENsRunBundleV3, ApprovalDecisionV1, RunReportV1};
use aidens_daemon_kit::DaemonControllerV1;
use aidens_queue_kit::QueueSnapshotV1;
use aidens_receipts::{
    CanonicalEventLog, CanonicalEventLogConfig, CanonicalEventLogEntry, RunBundleStore,
    RunBundleStoreConfig,
};
use aidens_schedule_kit::RecurringScheduleV1;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Schema name used when an approval decision is appended to the decision log.
pub const APPROVAL_DECISION_SCHEMA: &str = "ApprovalDecisionV1";
/// Owner crate of the `ApprovalDecisionV1` contract.
pub const APPROVAL_DECISION_OWNER: &str = "aidens-contracts";

/// Where the daemon queue lives. The namespace ID is derived from these three
/// strings exactly as `aidens-cli daemon` derives it, so pass the same root
/// string the daemon was started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueLocationV1 {
    pub root: String,
    pub name: String,
    pub owner: String,
}

/// The directories one desktop session reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopWorkspaceV1 {
    pub root: PathBuf,
    pub runs_dir: PathBuf,
    pub agents_dir: PathBuf,
    pub schedules_dir: PathBuf,
    pub approvals_dir: PathBuf,
    pub queue: QueueLocationV1,
}

impl DesktopWorkspaceV1 {
    /// Standard layout under `root`; the queue defaults match `aidens-cli daemon`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let queue_root = root.join("queue").display().to_string();
        Self {
            runs_dir: root.join("runs"),
            agents_dir: root.join("agents"),
            schedules_dir: root.join("schedules"),
            approvals_dir: root.join("approvals"),
            queue: QueueLocationV1 {
                root: queue_root,
                name: "default".into(),
                owner: "daemon".into(),
            },
            root,
        }
    }

    pub fn with_queue(mut self, queue: QueueLocationV1) -> Self {
        self.queue = queue;
        self
    }

    /// Create the workspace directories if they are missing.
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.root,
            &self.runs_dir,
            &self.agents_dir,
            &self.schedules_dir,
            &self.approvals_dir,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        Ok(())
    }

    /// Resolve a run directory name to its path, refusing anything that is
    /// not a single plain path segment inside `runs/`.
    pub fn run_dir(&self, name: &str) -> Result<PathBuf> {
        check_segment(name)?;
        Ok(self.runs_dir.join(name))
    }

    /// Resolve an agent directory name inside `agents/`.
    pub fn agent_dir(&self, name: &str) -> Result<PathBuf> {
        check_segment(name)?;
        Ok(self.agents_dir.join(name))
    }

    pub fn decision_log(&self) -> Result<CanonicalEventLog> {
        CanonicalEventLog::open(CanonicalEventLogConfig::for_root(&self.approvals_dir))
            .context("failed to open the approval decision log")
    }
}

fn check_segment(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        bail!("not a plain directory name: {name:?}");
    }
    Ok(())
}

/// Everything read from one run directory. Each part keeps its own read
/// error so a damaged file is shown, never silently treated as empty.
#[derive(Debug)]
pub struct LoadedRunV1 {
    pub dir_name: String,
    pub dir: PathBuf,
    pub report: Result<RunReportV1, String>,
    pub bundle: Option<Result<AiDENsRunBundleV3, String>>,
    pub bundle_store: Option<Result<BundleStoreCheckV1, String>>,
    pub receipts: Result<ReceiptLogCheckV1, String>,
    pub final_text: Option<String>,
    pub task_text: Option<String>,
}

/// The run bundle store's own index record, re-checked against the file.
#[derive(Debug, Clone)]
pub struct BundleStoreCheckV1 {
    pub run_id: String,
    pub content_digest: String,
    pub digest_verified: bool,
    pub support_tier: String,
    pub semantic_status: String,
}

/// The run's canonical receipt log with its chain re-verified.
#[derive(Debug, Clone)]
pub struct ReceiptLogCheckV1 {
    pub entries: Vec<CanonicalEventLogEntry>,
    pub chain_verified: bool,
}

/// List run directory names, newest first (names start with a UTC timestamp
/// when the desktop app created them; other names sort after).
pub fn list_run_dirs(workspace: &DesktopWorkspaceV1) -> Result<Vec<String>> {
    let mut names = list_subdirs(&workspace.runs_dir)?
        .into_iter()
        .filter(|name| {
            let dir = workspace.runs_dir.join(name);
            dir.join("run-report.json").exists() || dir.join("run-bundle.json").exists()
        })
        .collect::<Vec<_>>();
    names.sort();
    names.reverse();
    Ok(names)
}

pub fn load_run(workspace: &DesktopWorkspaceV1, dir_name: &str) -> Result<LoadedRunV1> {
    let dir = workspace.run_dir(dir_name)?;
    if !dir.is_dir() {
        bail!("run directory not found: {dir_name}");
    }
    let report = read_json::<RunReportV1>(&dir.join("run-report.json"));
    let bundle_path = dir.join("run-bundle.json");
    let bundle = bundle_path
        .exists()
        .then(|| read_json::<AiDENsRunBundleV3>(&bundle_path));
    let store_root = dir.join("receipts");
    let bundle_store = store_root
        .join("run-bundles")
        .join("index.ndjson")
        .exists()
        .then(|| check_bundle_store(&store_root, bundle.as_ref()));
    let receipts = check_receipt_log(&store_root);
    Ok(LoadedRunV1 {
        dir_name: dir_name.to_string(),
        report,
        bundle,
        bundle_store,
        receipts,
        final_text: read_optional_text(&dir.join("final.txt")),
        task_text: read_optional_text(&dir.join("task.md")),
        dir,
    })
}

fn check_bundle_store(
    store_root: &Path,
    bundle: Option<&Result<AiDENsRunBundleV3, String>>,
) -> Result<BundleStoreCheckV1, String> {
    let store = RunBundleStore::open(RunBundleStoreConfig::for_receipt_root(store_root))
        .map_err(|error| error.to_string())?;
    let run_id = match bundle {
        Some(Ok(bundle)) => bundle.run_id.clone(),
        _ => {
            let records = store.list_records().map_err(|error| error.to_string())?;
            match records.last() {
                Some(record) => record.run_id.clone(),
                None => return Err("run bundle store index is empty".into()),
            }
        }
    };
    let inspection = store.inspect(&run_id).map_err(|error| error.to_string())?;
    Ok(BundleStoreCheckV1 {
        run_id,
        content_digest: inspection.record.content_digest.hex().to_string(),
        digest_verified: inspection.digest_verified,
        support_tier: inspection.record.support_tier,
        semantic_status: inspection.record.semantic_status,
    })
}

fn check_receipt_log(store_root: &Path) -> Result<ReceiptLogCheckV1, String> {
    let records_path = store_root.join("canonical-receipts.ndjson");
    if !records_path.exists() {
        return Err("no canonical receipt log in this run".into());
    }
    let log = CanonicalEventLog::open(CanonicalEventLogConfig::for_root(store_root))
        .map_err(|error| error.to_string())?;
    let entries = log.list_records().map_err(|error| error.to_string())?;
    let chain_verified = log.verify_chain().map_err(|error| error.to_string())?;
    Ok(ReceiptLogCheckV1 {
        entries,
        chain_verified,
    })
}

/// Approval decisions recorded so far, oldest first, with the chain check.
#[derive(Debug, Clone)]
pub struct DecisionLogV1 {
    pub decisions: Vec<ApprovalDecisionV1>,
    pub chain_verified: bool,
    pub unreadable: Vec<String>,
}

pub fn load_decisions(workspace: &DesktopWorkspaceV1) -> Result<DecisionLogV1> {
    let log = workspace.decision_log()?;
    let entries = log
        .list_records()
        .context("failed to read the approval decision log")?;
    let chain_verified = log
        .verify_chain()
        .context("failed to verify the approval decision log")?;
    let mut decisions = Vec::new();
    let mut unreadable = Vec::new();
    for entry in entries {
        if entry.schema_name != APPROVAL_DECISION_SCHEMA {
            continue;
        }
        match serde_json::from_value::<ApprovalDecisionV1>(entry.body.clone()) {
            Ok(decision) if entry.verify_digest() => decisions.push(decision),
            Ok(_) => unreadable.push(format!("{}: content digest mismatch", entry.receipt_id)),
            Err(error) => unreadable.push(format!("{}: {error}", entry.receipt_id)),
        }
    }
    Ok(DecisionLogV1 {
        decisions,
        chain_verified,
        unreadable,
    })
}

/// An agent spec found under `agents/<name>/agent.json`.
#[derive(Debug, Clone)]
pub struct AgentEntryV1 {
    pub dir_name: String,
    pub spec: Result<AgentSpecV1, String>,
    pub default_task: Option<String>,
}

pub fn list_agents(workspace: &DesktopWorkspaceV1) -> Result<Vec<AgentEntryV1>> {
    let mut agents = Vec::new();
    for name in list_subdirs(&workspace.agents_dir)? {
        let dir = workspace.agents_dir.join(&name);
        let spec_path = dir.join("agent.json");
        if !spec_path.exists() {
            continue;
        }
        let spec = read_json::<AgentSpecV1>(&spec_path).and_then(|spec| {
            spec.validate()
                .map(|()| spec)
                .map_err(|codes| format!("AgentSpecV1 validation failed: {}", codes.join(",")))
        });
        agents.push(AgentEntryV1 {
            dir_name: name,
            spec,
            default_task: read_optional_text(&dir.join("task.md")),
        });
    }
    Ok(agents)
}

/// A schedule definition file and what reading it gave.
#[derive(Debug, Clone)]
pub struct ScheduleFileV1 {
    pub file_name: String,
    pub schedule: Result<RecurringScheduleV1, String>,
}

pub fn list_schedules(workspace: &DesktopWorkspaceV1) -> Result<Vec<ScheduleFileV1>> {
    let dir = &workspace.schedules_dir;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))?
    {
        let entry = entry.with_context(|| format!("failed to read {}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        files.push(ScheduleFileV1 {
            schedule: read_json::<RecurringScheduleV1>(&path),
            file_name,
        });
    }
    files.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(files)
}

/// What reading the queue gave: a snapshot, or the reason there is none.
#[derive(Debug, Clone)]
pub enum QueueReadV1 {
    Snapshot(Box<QueueSnapshotV1>),
    NotCreated { log_path: String },
    Failed(String),
}

pub fn read_queue(workspace: &DesktopWorkspaceV1) -> QueueReadV1 {
    let location = &workspace.queue;
    let log_path = Path::new(&location.root).join("queue.ndjson");
    if !log_path.exists() {
        return QueueReadV1::NotCreated {
            log_path: log_path.display().to_string(),
        };
    }
    let namespace = DaemonControllerV1::namespace(
        &location.root,
        location.name.clone(),
        location.owner.clone(),
    );
    match DaemonControllerV1::open_read_only(&location.root, namespace)
        .and_then(|daemon| daemon.snapshot())
    {
        Ok(snapshot) => QueueReadV1::Snapshot(Box::new(snapshot)),
        Err(error) => QueueReadV1::Failed(error.to_string()),
    }
}

fn list_subdirs(dir: &Path) -> Result<Vec<String>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))?
    {
        let entry = entry.with_context(|| format!("failed to read {}", dir.display()))?;
        if entry.path().is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if check_segment(&name).is_ok() {
                names.push(name);
            }
        }
    }
    names.sort();
    Ok(names)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("cannot parse {}: {error}", path.display()))
}

/// Optional display text: a missing file is `None`; any other read error is
/// shown in place of the text rather than hidden.
fn read_optional_text(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(format!("(could not read {}: {error})", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_and_agent_names_must_be_plain_segments() {
        let workspace = DesktopWorkspaceV1::at("/tmp/ws");
        assert!(workspace.run_dir("20261218T120000Z-abcd").is_ok());
        for bad in ["", ".", "..", "../etc", "a/b", "a\\b", "run name"] {
            assert!(workspace.run_dir(bad).is_err(), "{bad:?} should be refused");
            assert!(
                workspace.agent_dir(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn default_queue_location_matches_cli_defaults() {
        let workspace = DesktopWorkspaceV1::at("/tmp/ws");
        assert_eq!(workspace.queue.root, "/tmp/ws/queue");
        assert_eq!(workspace.queue.name, "default");
        assert_eq!(workspace.queue.owner, "daemon");
    }
}
