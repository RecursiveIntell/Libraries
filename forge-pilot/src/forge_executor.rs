//! R03 Forge executor: run exactly one closed, digest-bound paired-patch intent.
//!
//! # Authority boundary
//!
//! This module decides **nothing** about authority. The only admitted caller is
//! the recursive-agent native runner, which before launching this binary has:
//! verified an operator-signed Forge witness, durably issued and consumed a
//! single-use permit, re-hashed every staged byte (including `intent.json`)
//! against the signed request's `input_digest`, and placed the process inside a
//! Bubblewrap/seccomp sandbox with a read-only toolchain root, a read-only
//! staged-input root, one writable scratch root, and no network.
//!
//! Run outside that runner, this binary has no permission of its own; its
//! output is meaningful only as the bounded outcome recorded against that one
//! permit. It never reads daemon state and never treats any file as permission.
//!
//! # Contract
//!
//! argv: `forge-executor --toolchain-bin <abs-dir> <staged_input_root> <scratch_root>`
//! (the native runner appends the last two). Reads exactly
//! `<staged>/intent.json`; runs one paired experiment with a code-fixed
//! configuration (host backend inside the outer sandbox, default experiment
//! policy); writes exactly one `<scratch>/forge-result.json`, created with
//! `create_new` before execution so a second invocation into the same scratch
//! is refused (the single-execution fence; replay protection across scratch
//! roots belongs to the permit owner).
//!
//! # Exit codes (binary)
//!
//! * `0` — experiment completed; a `completed` record was written.
//! * `1` — experiment failed after reservation; a `failed` record was written.
//! * `2` — refused before any effect (usage, intent, fixture, toolchain
//!   preflight, replay). No result file is created by this process.
//! * `3` — an effect may have occurred and the result is untrustworthy:
//!   writing the result (or the failure record) failed after reservation.
//!
//! # Result file semantics
//!
//! The result path is reserved before the experiment and the final record is
//! written atomically (temp file in scratch, `sync_all`, rename onto the
//! reserved path). A reserved file that is **empty or unparseable** therefore
//! means the process died or could not finish after the effect began: the
//! outcome is `terminal_unknown`. [`read_result`] maps it to
//! [`ResultReadback::TerminalUnknown`] and never to failed or completed.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use forge_engine::{
    CargoAdapter, CheckKind, ExperimentConfig, ForgeConfig, HostBackend, PairedExperimentRunner,
    ProjectAdapter, PythonAdapter, StructuredPatch, TrialRecord, TrialSide,
};
use serde::{Deserialize, Serialize};

/// Exact schema identifier of the staged intent.
pub const FORGE_EXECUTOR_INTENT_SCHEMA_V1: &str = "forge-pilot.forge-executor-intent/v1";
/// Exact schema identifier of the result record. `v2` adds the binding echo
/// (`target_key`, `scope_namespace`) and per-side `*_checks_ran` evidence to
/// the R03 C record; a C-era `v1` record is never accepted (`read_result`
/// maps it to `TerminalUnknown`). The Rust type keeps its `V1` name as an
/// internal label; the wire string is the version authority.
pub const FORGE_EXECUTOR_RESULT_SCHEMA_V1: &str = "forge-pilot.forge-executor-result/v2";
/// File name of the staged intent inside the staged-input root.
pub const FORGE_EXECUTOR_INTENT_FILE: &str = "intent.json";
/// File name of the single result record inside the scratch root.
pub const FORGE_EXECUTOR_RESULT_FILE: &str = "forge-result.json";
/// Upper bound on the intent file. Larger inputs are refused unread.
pub const MAX_INTENT_BYTES: u64 = 4 * 1024 * 1024;

/// Upper bound on a result file [`read_result`] will parse.
pub const MAX_RESULT_BYTES: u64 = 1024 * 1024;
/// Exact schema identifier of the evidence record written beside a
/// `completed` result.
pub const FORGE_EXECUTOR_EVIDENCE_SCHEMA_V1: &str = "forge-pilot.forge-executor-evidence/v1";
/// File name of the evidence record inside the scratch root.
pub const FORGE_EXECUTOR_EVIDENCE_FILE: &str = "forge-evidence.json";
/// Upper bound on an evidence file [`read_evidence`] will parse.
pub const MAX_EVIDENCE_BYTES: u64 = 16 * 1024 * 1024;
/// Upper bound on a toolchain preflight probe (`cargo --version`).
const PREFLIGHT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Environment keys the binary keeps (and sets); every other inherited
/// variable is removed before the runtime starts.
pub const CHILD_ENVIRONMENT_KEYS: [&str; 4] = ["PATH", "HOME", "CARGO_HOME", "CARGO_NET_OFFLINE"];

/// Typed executor errors. Every variant is decided before an effect except
/// [`ForgeExecutorError::Experiment`], [`ForgeExecutorError::UnsupportedFixture`]
/// (decided after reservation, recorded as `failed`) and
/// [`ForgeExecutorError::PostEffectIo`] (effect may have occurred, untrusted).
#[derive(Debug, thiserror::Error)]
pub enum ForgeExecutorError {
    #[error("usage: forge-executor --toolchain-bin <abs-dir> <staged_input_root> <scratch_root>")]
    Usage,
    #[error("forge executor path must be an existing absolute directory: {0}")]
    InvalidRoot(String),
    #[error("intent.json is missing, not a regular file, a symlink, or too large")]
    IntentUnreadable,
    #[error("intent.json is malformed: {0}")]
    IntentMalformed(String),
    #[error("intent schema is not {FORGE_EXECUTOR_INTENT_SCHEMA_V1}")]
    IntentSchema,
    #[error("intent fixture_dir escapes or is not a directory inside the staged root")]
    FixtureEscape,
    #[error("toolchain unavailable: {0}")]
    ToolchainUnavailable(String),
    #[error("fixture is not a supported Cargo project")]
    UnsupportedFixture,
    #[error("result file already exists; this intent was already executed")]
    AlreadyExecuted,
    #[error("paired experiment failed: {0}")]
    Experiment(String),
    /// The engine returned a result, but at least one side did not actually
    /// execute its checks (for example Cargo could not spawn `rustc`). Such a
    /// run is recorded as `failed`, never as a `completed` measurement.
    #[error("checks did not execute on the {0} side; no measurement exists")]
    ChecksNotExecuted(&'static str),
    /// The experiment completed but its canonical evidence record could not
    /// be built or published. Recorded as `failed`: a completed measurement
    /// without durable evidence is not admitted.
    #[error("evidence record unavailable: {0}")]
    EvidenceUnavailable(String),
    /// Post-reservation I/O failure: the experiment effect may have happened
    /// and no trustworthy result record exists. Carries the original
    /// experiment error (when there was one) alongside the write error.
    #[error(
        "effect may have occurred and the result is untrustworthy: write failed: {write}{}",
        .experiment.as_ref().map(|e| format!("; original experiment error: {e}")).unwrap_or_default()
    )]
    PostEffectIo {
        experiment: Option<String>,
        write: String,
    },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl ForgeExecutorError {
    /// Stable discriminant recorded in a failure result.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::InvalidRoot(..) => "invalid_root",
            Self::IntentUnreadable => "intent_unreadable",
            Self::IntentMalformed(..) => "intent_malformed",
            Self::IntentSchema => "intent_schema",
            Self::FixtureEscape => "fixture_escape",
            Self::ToolchainUnavailable(..) => "toolchain_unavailable",
            Self::UnsupportedFixture => "unsupported_fixture",
            Self::AlreadyExecuted => "already_executed",
            Self::Experiment(..) => "experiment",
            Self::ChecksNotExecuted(..) => "checks_not_executed",
            Self::EvidenceUnavailable(..) => "evidence_unavailable",
            Self::PostEffectIo { .. } => "post_effect_io",
            Self::Io(..) => "io",
        }
    }

    /// Process exit code for this error. `1` only for failures recorded in a
    /// `failed` result; `3` when an effect may have occurred and the result
    /// is untrustworthy; `2` for everything refused before any effect.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Experiment(..)
            | Self::UnsupportedFixture
            | Self::ChecksNotExecuted(..)
            | Self::EvidenceUnavailable(..) => 1,
            Self::PostEffectIo { .. } => 3,
            _ => 2,
        }
    }
}

/// Closed, staged intent. Experiment configuration is deliberately absent:
/// it is fixed in code and never caller-selectable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeExecutorIntentV1 {
    pub schema: String,
    pub request_id: String,
    pub target_key: String,
    pub scope_namespace: String,
    /// Relative path of the Cargo fixture inside the staged-input root.
    pub fixture_dir: String,
    pub patch: StructuredPatch,
}

/// The single bounded result record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeExecutorResultV1 {
    pub schema: String,
    pub request_id: String,
    /// Echo of the intent's `target_key`, so a consumer can check the binding
    /// without re-deriving it.
    pub target_key: String,
    /// Echo of the intent's `scope_namespace`.
    pub scope_namespace: String,
    /// `completed` or `failed`.
    pub status: String,
    pub run_id: Option<String>,
    pub improvements: Option<u32>,
    pub regressions: Option<u32>,
    /// `Some(true)` only when the engine reported fully executed check
    /// outcomes (fmt, clippy, test) for every baseline side; `None` when no
    /// experiment result exists (failed record).
    pub baseline_checks_ran: Option<bool>,
    /// Same as `baseline_checks_ran`, for the candidate (patched) side.
    pub candidate_checks_ran: Option<bool>,
    pub error_kind: Option<String>,
}

impl ForgeExecutorResultV1 {
    /// True only when the engine reported executed checks on both sides.
    /// `completed` with `checks_ran() == false` is not meaningful evidence.
    pub fn checks_ran(&self) -> bool {
        self.baseline_checks_ran == Some(true) && self.candidate_checks_ran == Some(true)
    }
}

/// What a reader finds at the result path. An empty or unparseable file is
/// `TerminalUnknown`, never failed or completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultReadback {
    /// No file: the executor never reserved a result in this scratch.
    Absent,
    /// Reserved but not trustworthy: empty, unparseable, oversize, a symlink,
    /// wrong schema, or internally inconsistent.
    TerminalUnknown,
    /// A well-formed `completed` record. Consumers must still check
    /// [`ForgeExecutorResultV1::checks_ran`] before treating it as evidence.
    Completed(ForgeExecutorResultV1),
    /// A well-formed `failed` record.
    Failed(ForgeExecutorResultV1),
}

/// Read and classify a result file. Anything that is not a complete,
/// self-consistent record maps to [`ResultReadback::TerminalUnknown`].
pub fn read_result(path: &Path) -> ResultReadback {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ResultReadback::Absent
        }
        Err(_) => return ResultReadback::TerminalUnknown,
    };
    if !metadata.file_type().is_file() || metadata.len() == 0 || metadata.len() > MAX_RESULT_BYTES {
        return ResultReadback::TerminalUnknown;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return ResultReadback::TerminalUnknown;
    };
    let Ok(result) = serde_json::from_slice::<ForgeExecutorResultV1>(&bytes) else {
        return ResultReadback::TerminalUnknown;
    };
    if result.schema != FORGE_EXECUTOR_RESULT_SCHEMA_V1 {
        return ResultReadback::TerminalUnknown;
    }
    match result.status.as_str() {
        "completed"
            if result.run_id.is_some()
                && result.improvements.is_some()
                && result.regressions.is_some()
                && result.checks_ran()
                && result.error_kind.is_none() =>
        {
            ResultReadback::Completed(result)
        }
        "failed"
            if result.error_kind.is_some()
                && result.improvements.is_none()
                && result.regressions.is_none() =>
        {
            ResultReadback::Failed(result)
        }
        _ => ResultReadback::TerminalUnknown,
    }
}

/// Parsed, validated argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeExecutorArgs {
    pub toolchain_bin: PathBuf,
    pub staged_input_root: PathBuf,
    pub scratch_root: PathBuf,
}

fn existing_absolute_dir(raw: &str) -> Result<PathBuf, ForgeExecutorError> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(ForgeExecutorError::InvalidRoot(raw.into()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| ForgeExecutorError::InvalidRoot(raw.into()))?;
    if !canonical.is_dir() {
        return Err(ForgeExecutorError::InvalidRoot(raw.into()));
    }
    Ok(canonical)
}

/// Parse the exact argv shape (excluding argv[0]). Anything else is refused.
pub fn parse_args(args: &[String]) -> Result<ForgeExecutorArgs, ForgeExecutorError> {
    match args {
        [flag, toolchain, staged, scratch] if flag == "--toolchain-bin" => Ok(ForgeExecutorArgs {
            toolchain_bin: existing_absolute_dir(toolchain)?,
            staged_input_root: existing_absolute_dir(staged)?,
            scratch_root: existing_absolute_dir(scratch)?,
        }),
        _ => Err(ForgeExecutorError::Usage),
    }
}

/// Fixed child environment for the paired experiment. Applied by the binary
/// before its async runtime starts; returned here so it is testable.
pub fn child_environment(args: &ForgeExecutorArgs) -> Vec<(String, String)> {
    let home = args.scratch_root.join("home");
    vec![
        (
            "PATH".into(),
            format!("{}:/usr/bin", args.toolchain_bin.display()),
        ),
        ("HOME".into(), home.display().to_string()),
        (
            "CARGO_HOME".into(),
            home.join(".cargo").display().to_string(),
        ),
        ("CARGO_NET_OFFLINE".into(), "true".into()),
    ]
}

/// Read and validate the staged intent; resolve its fixture inside `staged`.
pub fn load_intent(staged: &Path) -> Result<(ForgeExecutorIntentV1, PathBuf), ForgeExecutorError> {
    let path = staged.join(FORGE_EXECUTOR_INTENT_FILE);
    let metadata =
        std::fs::symlink_metadata(&path).map_err(|_| ForgeExecutorError::IntentUnreadable)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_INTENT_BYTES {
        return Err(ForgeExecutorError::IntentUnreadable);
    }
    let bytes = std::fs::read(&path).map_err(|_| ForgeExecutorError::IntentUnreadable)?;
    let intent: ForgeExecutorIntentV1 = serde_json::from_slice(&bytes)
        .map_err(|error| ForgeExecutorError::IntentMalformed(error.to_string()))?;
    if intent.schema != FORGE_EXECUTOR_INTENT_SCHEMA_V1 {
        return Err(ForgeExecutorError::IntentSchema);
    }
    let fixture = resolve_fixture(staged, &intent.fixture_dir)?;
    Ok((intent, fixture))
}

/// `fixture_dir` must be a non-empty relative path of plain components, and
/// must resolve (following no escape) to a directory inside `staged`.
fn resolve_fixture(staged: &Path, fixture_dir: &str) -> Result<PathBuf, ForgeExecutorError> {
    let relative = Path::new(fixture_dir);
    if fixture_dir.is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ForgeExecutorError::FixtureEscape);
    }
    let staged = staged
        .canonicalize()
        .map_err(|_| ForgeExecutorError::FixtureEscape)?;
    let resolved = staged
        .join(relative)
        .canonicalize()
        .map_err(|_| ForgeExecutorError::FixtureEscape)?;
    if !resolved.starts_with(&staged) || resolved == staged || !resolved.is_dir() {
        return Err(ForgeExecutorError::FixtureEscape);
    }
    Ok(resolved)
}

/// Reserve the single result file. `create_new` is the one guard against a
/// second execution of the same staged intent.
fn reserve_result(scratch: &Path) -> Result<std::fs::File, ForgeExecutorError> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(scratch.join(FORGE_EXECUTOR_RESULT_FILE))
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => ForgeExecutorError::AlreadyExecuted,
            _ => ForgeExecutorError::Io(error),
        })
}

/// Seam for the post-reservation record write (tests inject failures).
pub type ResultWriter = dyn Fn(&Path, &ForgeExecutorResultV1) -> std::io::Result<()>;

/// Durable evidence for one `completed` execution: the canonical evidence
/// bundle built by the existing Forge bundle owner from the engine result,
/// bound to the request by id, target, scope, run id and patch hash.
///
/// It is written before the `completed` result is published, so a reader that
/// finds a `completed` result also finds its evidence; a run whose evidence
/// cannot be written is recorded as `failed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeExecutorEvidenceV1 {
    pub schema: String,
    pub request_id: String,
    pub target_key: String,
    pub scope_namespace: String,
    pub run_id: String,
    pub patch_hash: String,
    pub source_hash: String,
    pub bundle: semantic_memory_forge::EvidenceBundle,
}

impl ForgeExecutorEvidenceV1 {
    /// The local authoring bundle reconstructed from the canonical bundle,
    /// for the canonical export/import path.
    pub fn local_bundle(
        &self,
    ) -> Result<forge_engine::ExperimentEvidenceBundle, EvidenceReadError> {
        forge_engine::ExperimentEvidenceBundle::from_canonical_evidence_bundle(&self.bundle)
            .map_err(|error| EvidenceReadError::Malformed(error.to_string()))
    }
}

/// Why evidence for a result could not be read back.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceReadError {
    #[error("the result is not a completed record; no evidence is expected")]
    NotCompleted,
    #[error("no evidence file beside a completed result")]
    Absent,
    #[error("evidence file is not a regular file, is empty, or is too large")]
    Unreadable,
    #[error("evidence file is malformed: {0}")]
    Malformed(String),
    #[error("evidence does not match the result: {0}")]
    BindingMismatch(&'static str),
}

/// Seam for the post-execution evidence write (tests inject failures).
pub type EvidenceWriter = dyn Fn(&Path, &ForgeExecutorEvidenceV1) -> std::io::Result<()>;

/// Publish `evidence` at `<scratch>/forge-evidence.json` without replacing an
/// existing file: temp file, `sync_all`, hard link onto the final name (fails
/// if it exists), remove the temp, sync the directory.
pub fn write_evidence_atomic(
    scratch: &Path,
    evidence: &ForgeExecutorEvidenceV1,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(evidence)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_EVIDENCE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "evidence record exceeds MAX_EVIDENCE_BYTES",
        ));
    }
    let temp = scratch.join(format!(
        ".{FORGE_EXECUTOR_EVIDENCE_FILE}.tmp-{}",
        std::process::id()
    ));
    let write = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::hard_link(&temp, scratch.join(FORGE_EXECUTOR_EVIDENCE_FILE))
    })();
    let _ = std::fs::remove_file(&temp);
    write?;
    std::fs::File::open(scratch)?.sync_all()
}

/// Build the evidence record with the existing patch bundle owner.
fn build_evidence(
    intent: &ForgeExecutorIntentV1,
    experiment: &forge_engine::ExperimentResult,
) -> ForgeExecutorEvidenceV1 {
    let plan = crate::act::PlanKind::PairedPatch {
        fixture_path: intent.fixture_dir.clone(),
        patch: intent.patch.clone(),
        experiment_config: ExperimentConfig::default(),
        description: format!("forge-executor request {}", intent.request_id),
    };
    let bundle =
        crate::bundle_builder::build_bundle_from_patch(crate::bundle_builder::PatchBundleInput {
            plan: &plan,
            target_key: &intent.target_key,
            trace_id: None,
            scope_namespace: &intent.scope_namespace,
            experiment_result: experiment,
            known_threats: vec![
                "forge-executor development checks; not an independent evaluator".into(),
            ],
        });
    ForgeExecutorEvidenceV1 {
        schema: FORGE_EXECUTOR_EVIDENCE_SCHEMA_V1.into(),
        request_id: intent.request_id.clone(),
        target_key: intent.target_key.clone(),
        scope_namespace: intent.scope_namespace.clone(),
        run_id: experiment.run_id.clone(),
        patch_hash: experiment.patch_hash.clone(),
        source_hash: experiment.source_hash.clone(),
        bundle: bundle.to_canonical_evidence_bundle(),
    }
}

/// Read and verify the evidence written beside `result`, without re-running
/// anything. Every binding to the result is checked, and the canonical bundle
/// must round-trip to a local bundle carrying the same run id and patch hash.
pub fn read_evidence(
    scratch: &Path,
    result: &ForgeExecutorResultV1,
) -> Result<ForgeExecutorEvidenceV1, EvidenceReadError> {
    if result.status != "completed" {
        return Err(EvidenceReadError::NotCompleted);
    }
    let path = scratch.join(FORGE_EXECUTOR_EVIDENCE_FILE);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(EvidenceReadError::Absent)
        }
        Err(_) => return Err(EvidenceReadError::Unreadable),
    };
    if !metadata.file_type().is_file() || metadata.len() == 0 || metadata.len() > MAX_EVIDENCE_BYTES
    {
        return Err(EvidenceReadError::Unreadable);
    }
    let bytes = std::fs::read(&path).map_err(|_| EvidenceReadError::Unreadable)?;
    let evidence: ForgeExecutorEvidenceV1 = serde_json::from_slice(&bytes)
        .map_err(|error| EvidenceReadError::Malformed(error.to_string()))?;
    if evidence.schema != FORGE_EXECUTOR_EVIDENCE_SCHEMA_V1 {
        return Err(EvidenceReadError::BindingMismatch("schema"));
    }
    if evidence.request_id != result.request_id {
        return Err(EvidenceReadError::BindingMismatch("request_id"));
    }
    if evidence.target_key != result.target_key {
        return Err(EvidenceReadError::BindingMismatch("target_key"));
    }
    if evidence.scope_namespace != result.scope_namespace {
        return Err(EvidenceReadError::BindingMismatch("scope_namespace"));
    }
    if result.run_id.as_deref() != Some(evidence.run_id.as_str()) {
        return Err(EvidenceReadError::BindingMismatch("run_id"));
    }
    let local = evidence.local_bundle()?;
    if local.run_id.as_deref() != Some(evidence.run_id.as_str()) {
        return Err(EvidenceReadError::BindingMismatch("bundle run_id"));
    }
    if local.patch_hash.as_deref() != Some(evidence.patch_hash.as_str()) {
        return Err(EvidenceReadError::BindingMismatch("bundle patch_hash"));
    }
    let diff = local
        .experiment_diff
        .as_ref()
        .ok_or(EvidenceReadError::BindingMismatch("bundle diff"))?;
    if Some(diff.improvements) != result.improvements
        || Some(diff.regressions) != result.regressions
    {
        return Err(EvidenceReadError::BindingMismatch("bundle diff counts"));
    }
    Ok(evidence)
}

/// Atomically publish `result` at `<scratch>/forge-result.json`: temp file in
/// scratch, `sync_all`, rename onto the reserved path, then sync the directory.
/// The reserved file stays the single-execution fence; this only replaces its
/// (empty) content with a complete record.
pub fn write_result_atomic(scratch: &Path, result: &ForgeExecutorResultV1) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(result)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let temp = scratch.join(format!(
        ".{FORGE_EXECUTOR_RESULT_FILE}.tmp-{}",
        std::process::id()
    ));
    let write = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, scratch.join(FORGE_EXECUTOR_RESULT_FILE))
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&temp);
        return write;
    }
    std::fs::File::open(scratch)?.sync_all()
}

/// Check kinds one executed side must report, exactly once each.
const EXPECTED_CHECKS: [CheckKind; 3] = [CheckKind::Fmt, CheckKind::Clippy, CheckKind::Test];

/// Cargo/std diagnostics meaning a check driver was never executed. A check
/// whose output carries one of these is treated as producing no verdict about
/// the code, even though Cargo exited and the output parsed.
///
/// This is a second layer behind [`PREFLIGHT_PROBES`], which is the primary
/// guarantee. It is deliberately conservative: a fixture whose own output
/// contains one of these strings is recorded `failed` (`checks_not_executed`)
/// rather than measured. That refuses an honest run; it never fabricates one.
const TOOLCHAIN_SPAWN_FAILURE_MARKERS: [&str; 4] = [
    "(never executed)",
    "the CLOEXEC pipe failed",
    "could not execute process",
    "error: no such command:",
];

/// `CommandOutput::exit_code` is `-1` when the child was killed by a signal
/// (no exit status); such a check produced no verdict either.
const SIGNALLED_EXIT_CODE: i32 = -1;

fn toolchain_spawn_failed(output: &forge_engine::CommandOutput) -> bool {
    output.exit_code == SIGNALLED_EXIT_CODE
        || TOOLCHAIN_SPAWN_FAILURE_MARKERS
            .iter()
            .any(|marker| output.stderr.contains(marker) || output.stdout.contains(marker))
}

/// True only when the engine reports at least one trial for `side` and every
/// such trial completed with a physical output and a parsed outcome for each
/// of fmt, clippy and test. Never inferred from pass/fail flags or diffs.
fn side_checks_ran(trials: &[TrialRecord], side: TrialSide) -> bool {
    let mut seen = false;
    for trial in trials.iter().filter(|trial| trial.side == side) {
        seen = true;
        let kinds_ok = EXPECTED_CHECKS.iter().all(|kind| {
            trial
                .check_outputs
                .iter()
                .filter(|output| &output.check_kind == kind)
                .count()
                == 1
        });
        if !trial.completed
            || !kinds_ok
            || trial.check_outputs.len() != EXPECTED_CHECKS.len()
            || trial.raw_command_outputs.len() != EXPECTED_CHECKS.len()
            || trial.raw_command_outputs.iter().any(Option::is_none)
            || trial
                .raw_command_outputs
                .iter()
                .flatten()
                .any(toolchain_spawn_failed)
        {
            return false;
        }
    }
    seen
}

fn toolchain_unavailable(reason: impl Into<String>) -> ForgeExecutorError {
    ForgeExecutorError::ToolchainUnavailable(reason.into())
}

/// Version probes run before reservation. Each must exit 0 under the fixed
/// child environment. `cargo fmt`/`cargo clippy` prove the fmt and clippy
/// drivers are installed and can be spawned by Cargo, so a minimal-profile
/// toolchain (`no such command: clippy`) is refused instead of measured.
const PREFLIGHT_PROBES: [(&str, &[&str]); 4] = [
    ("cargo", &["--version"]),
    ("rustc", &["--version"]),
    ("cargo", &["fmt", "--version"]),
    ("cargo", &["clippy", "--version"]),
];

/// Refuse before reservation unless `toolchain_bin/{cargo,rustc}` are
/// executable regular files and every [`PREFLIGHT_PROBES`] entry exits 0
/// under the fixed child environment. A toolchain that cannot run a check
/// would otherwise make baseline and candidate fail identically and yield a
/// meaningless clean diff.
pub fn preflight_toolchain(
    args: &ForgeExecutorArgs,
    fixture: &Path,
) -> Result<(), ForgeExecutorError> {
    // A Python fixture is admitted against the same explicit toolchain
    // directory as Cargo: `python3.14` and `ruff` must be executable regular
    // files there. No PATH or default-interpreter fallback.
    if !CargoAdapter::detect(fixture) && PythonAdapter::detect(fixture) {
        for tool in ["python3.14", "ruff"] {
            let path = args.toolchain_bin.join(tool);
            let metadata = std::fs::metadata(&path)
                .map_err(|_| toolchain_unavailable(format!("{tool} not found in toolchain bin")))?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                return Err(toolchain_unavailable(format!(
                    "{tool} is not an executable regular file"
                )));
            }
        }
        let probes: [(&str, &[&str]); 2] =
            [("python3.14", &["--version"]), ("ruff", &["--version"])];
        for (tool, probe_args) in probes {
            probe_tool(args, tool, probe_args)?;
        }
        return Ok(());
    }
    for tool in ["cargo", "rustc"] {
        let path = args.toolchain_bin.join(tool);
        let metadata = std::fs::metadata(&path)
            .map_err(|_| toolchain_unavailable(format!("{tool} not found in toolchain bin")))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(toolchain_unavailable(format!(
                "{tool} is not an executable regular file"
            )));
        }
    }
    for (tool, probe_args) in PREFLIGHT_PROBES {
        probe_tool(args, tool, probe_args)?;
    }
    Ok(())
}

/// Run one preflight probe under the fixed child environment, bounded by
/// [`PREFLIGHT_TIMEOUT`]. Shared by the Cargo and Python admissions so both
/// languages are held to the same "the tool can actually run" bar.
fn probe_tool(
    args: &ForgeExecutorArgs,
    tool: &str,
    probe_args: &[&str],
) -> Result<(), ForgeExecutorError> {
    let path = args.toolchain_bin.join(tool);
    let label = format!("{tool} {}", probe_args.join(" "));
    let mut child = std::process::Command::new(&path)
        .args(probe_args)
        .env_clear()
        .envs(child_environment(args))
        .current_dir(&args.scratch_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| toolchain_unavailable(format!("{label} cannot start: {error}")))?;
    let deadline = std::time::Instant::now() + PREFLIGHT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(toolchain_unavailable(format!("{label} timed out")));
            }
            Err(error) => return Err(toolchain_unavailable(format!("{label}: {error}"))),
        }
    };
    if !status.success() {
        return Err(toolchain_unavailable(format!("{label} exited {status}")));
    }
    Ok(())
}

/// Code-fixed engine configuration: host backend (the outer native sandbox is
/// the containment), default policy. Never caller-selectable.
///
/// The backend itself is built by [`executor_backend`], which is also fixed in
/// code: the executor runs inside a no-socket sandbox, so it must use the
/// socket-free host command path and never the tokio-process path.
fn executor_forge_config() -> ForgeConfig {
    ForgeConfig {
        execution_backend_preference: "host".into(),
        ..ForgeConfig::default()
    }
}

/// The executor's only execution backend: the host backend on the
/// socket-free command path (`std::process` child, blocking signal-free wait).
/// Not selectable through intent, argv or environment.
fn executor_backend(config: &ForgeConfig) -> HostBackend {
    HostBackend::new_socket_free(config)
}

/// One adapter chosen for a fixture, so `PairedExperimentRunner` can run
/// either language through the same `ProjectAdapter` call sites.
///
/// Selection is by the fixture's own manifest (`Cargo.toml` / `pyproject.toml`)
/// and is never caller-selectable. Both variants are already-qualified owners
/// in `forge-engine`; this enum only removes the hard-wire, it adds no new
/// check semantics.
enum SelectedAdapter {
    Cargo(CargoAdapter),
    Python(PythonAdapter),
}

impl ProjectAdapter for SelectedAdapter {
    fn detect(workspace: &Path) -> bool {
        CargoAdapter::detect(workspace) || PythonAdapter::detect(workspace)
    }

    fn name(&self) -> &str {
        match self {
            Self::Cargo(adapter) => adapter.name(),
            Self::Python(adapter) => adapter.name(),
        }
    }

    fn check_commands(&self, config: &ForgeConfig) -> Vec<forge_engine::CheckCommand> {
        match self {
            Self::Cargo(adapter) => adapter.check_commands(config),
            Self::Python(adapter) => adapter.check_commands(config),
        }
    }

    fn parse_check_output(
        &self,
        cmd: &forge_engine::CheckCommand,
        stdout: &str,
        stderr: &str,
        exit_code: i32,
    ) -> forge_engine::ParsedCheckOutput {
        match self {
            Self::Cargo(adapter) => adapter.parse_check_output(cmd, stdout, stderr, exit_code),
            Self::Python(adapter) => adapter.parse_check_output(cmd, stdout, stderr, exit_code),
        }
    }

    fn toolchain_provenance(
        &self,
        workspace: &Path,
    ) -> Option<forge_engine::ToolchainProvenanceV1> {
        match self {
            Self::Cargo(adapter) => adapter.toolchain_provenance(workspace),
            Self::Python(adapter) => adapter.toolchain_provenance(workspace),
        }
    }
}

/// Select the adapter for a fixture. A Cargo fixture wins if both manifests
/// exist (a Rust workspace may vendor Python); a Python fixture is admitted
/// only when its tools are present in the same explicit toolchain directory
/// the Cargo tools come from. No PATH or default-interpreter fallback.
fn select_adapter(
    fixture: &Path,
    toolchain_bin: &Path,
) -> Result<SelectedAdapter, ForgeExecutorError> {
    if CargoAdapter::detect(fixture) {
        return Ok(SelectedAdapter::Cargo(CargoAdapter));
    }
    if PythonAdapter::detect(fixture) {
        let adapter = PythonAdapter::new_socket_free(
            toolchain_bin.join("python3.14"),
            toolchain_bin.join("ruff"),
        )
        .map_err(|error| toolchain_unavailable(format!("python adapter refused: {error}")))?;
        return Ok(SelectedAdapter::Python(adapter));
    }
    Err(ForgeExecutorError::UnsupportedFixture)
}

async fn run_experiment(
    fixture: &Path,
    toolchain_bin: &Path,
    patch: &StructuredPatch,
) -> Result<forge_engine::ExperimentResult, ForgeExecutorError> {
    let config = executor_forge_config();
    let adapter = select_adapter(fixture, toolchain_bin)?;
    let backend = executor_backend(&config);
    let runner = PairedExperimentRunner::new(&backend, &adapter, &config);
    runner
        .run(fixture, patch, &ExperimentConfig::default())
        .await
        .map_err(|error| ForgeExecutorError::Experiment(error.to_string()))
}

/// Execute one staged intent. Validation and toolchain preflight happen
/// before the result file is reserved and leave scratch untouched. After
/// reservation exactly one record is published atomically: `completed` on
/// success, `failed` (with the original error returned) on experiment failure.
/// If the record cannot be written the effect may have happened and the
/// result is untrustworthy: [`ForgeExecutorError::PostEffectIo`] (exit 3).
pub async fn execute(
    args: &ForgeExecutorArgs,
) -> Result<ForgeExecutorResultV1, ForgeExecutorError> {
    execute_with_writers(args, &write_result_atomic, &write_evidence_atomic).await
}

/// [`execute`] with an injectable record writer. Test seam for post-reservation
/// write failures; production callers use [`execute`].
#[doc(hidden)]
pub async fn execute_with_writer(
    args: &ForgeExecutorArgs,
    writer: &ResultWriter,
) -> Result<ForgeExecutorResultV1, ForgeExecutorError> {
    execute_with_writers(args, writer, &write_evidence_atomic).await
}

/// [`execute`] with injectable record and evidence writers. Test seam only.
#[doc(hidden)]
pub async fn execute_with_writers(
    args: &ForgeExecutorArgs,
    writer: &ResultWriter,
    evidence_writer: &EvidenceWriter,
) -> Result<ForgeExecutorResultV1, ForgeExecutorError> {
    let (intent, fixture) = load_intent(&args.staged_input_root)?;
    preflight_toolchain(args, &fixture)?;
    // The reserved file is the single-execution fence; its content stays empty
    // (read back as `terminal_unknown`) until the atomic publish below.
    drop(reserve_result(&args.scratch_root)?);
    let base = |status: &str| ForgeExecutorResultV1 {
        schema: FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
        request_id: intent.request_id.clone(),
        target_key: intent.target_key.clone(),
        scope_namespace: intent.scope_namespace.clone(),
        status: status.into(),
        run_id: None,
        improvements: None,
        regressions: None,
        baseline_checks_ran: None,
        candidate_checks_ran: None,
        error_kind: None,
    };
    match run_experiment(&fixture, &args.toolchain_bin, &intent.patch).await {
        Ok(experiment) => {
            let baseline_ran = side_checks_ran(&experiment.trials, TrialSide::Baseline);
            let candidate_ran = side_checks_ran(&experiment.trials, TrialSide::Patched);
            if !baseline_ran || !candidate_ran {
                let error = ForgeExecutorError::ChecksNotExecuted(if baseline_ran {
                    "candidate"
                } else {
                    "baseline"
                });
                let failed = ForgeExecutorResultV1 {
                    run_id: Some(experiment.run_id.clone()),
                    baseline_checks_ran: Some(baseline_ran),
                    candidate_checks_ran: Some(candidate_ran),
                    error_kind: Some(error.kind().into()),
                    ..base("failed")
                };
                return match writer(&args.scratch_root, &failed) {
                    Ok(()) => Err(error),
                    Err(write) => Err(ForgeExecutorError::PostEffectIo {
                        experiment: Some(error.to_string()),
                        write: write.to_string(),
                    }),
                };
            }
            // Durable evidence first: a `completed` result is published only
            // after its canonical evidence is on disk.
            let evidence = build_evidence(&intent, &experiment);
            if let Err(write) = evidence_writer(&args.scratch_root, &evidence) {
                let error = ForgeExecutorError::EvidenceUnavailable(write.to_string());
                let failed = ForgeExecutorResultV1 {
                    run_id: Some(experiment.run_id.clone()),
                    baseline_checks_ran: Some(baseline_ran),
                    candidate_checks_ran: Some(candidate_ran),
                    error_kind: Some(error.kind().into()),
                    ..base("failed")
                };
                return match writer(&args.scratch_root, &failed) {
                    Ok(()) => Err(error),
                    Err(write) => Err(ForgeExecutorError::PostEffectIo {
                        experiment: Some(error.to_string()),
                        write: write.to_string(),
                    }),
                };
            }
            let result = ForgeExecutorResultV1 {
                run_id: Some(experiment.run_id.clone()),
                improvements: Some(experiment.diff.improvements),
                regressions: Some(experiment.diff.regressions),
                baseline_checks_ran: Some(baseline_ran),
                candidate_checks_ran: Some(candidate_ran),
                ..base("completed")
            };
            writer(&args.scratch_root, &result).map_err(|error| {
                ForgeExecutorError::PostEffectIo {
                    experiment: None,
                    write: error.to_string(),
                }
            })?;
            Ok(result)
        }
        Err(error) => {
            let failed = ForgeExecutorResultV1 {
                error_kind: Some(error.kind().into()),
                ..base("failed")
            };
            match writer(&args.scratch_root, &failed) {
                Ok(()) => Err(error),
                Err(write) => Err(ForgeExecutorError::PostEffectIo {
                    experiment: Some(error.to_string()),
                    write: write.to_string(),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P7 S4: the executor's adapter enum forwards toolchain provenance; a
    /// missing forward would silently drop the Python record.
    #[test]
    fn selected_adapter_forwards_toolchain_provenance() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), b"[project]\nname='p'\n").unwrap();
        assert!(SelectedAdapter::Cargo(CargoAdapter)
            .toolchain_provenance(dir.path())
            .is_none());
        let tool = |key: &str| {
            let path = PathBuf::from(std::env::var_os(key).unwrap_or_default());
            assert!(path.is_absolute() && path.is_file(), "missing {key}");
            path
        };
        let python =
            PythonAdapter::new_socket_free(tool("FORGE_TEST_PYTHON"), tool("FORGE_TEST_RUFF"))
                .unwrap();
        let expected = python.toolchain_provenance(dir.path());
        let forwarded = SelectedAdapter::Python(python).toolchain_provenance(dir.path());
        assert!(forwarded.is_some());
        assert_eq!(forwarded, expected);
    }
    use forge_engine::{CacheMode, CommandOutput, ExecutionBackendKind, ParsedCheckOutput};

    fn parsed(kind: CheckKind) -> ParsedCheckOutput {
        ParsedCheckOutput {
            check_kind: kind,
            ..Default::default()
        }
    }

    fn raw() -> Option<CommandOutput> {
        Some(CommandOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: 0,
        })
    }

    fn trial(side: TrialSide, completed: bool, kinds: &[CheckKind], raws: usize) -> TrialRecord {
        TrialRecord {
            side,
            pair_index: 1,
            trial_id: "t".into(),
            workspace_path: PathBuf::new(),
            baseline_fingerprint: String::new(),
            completed,
            check_outputs: kinds.iter().cloned().map(parsed).collect(),
            raw_command_outputs: (0..raws).map(|_| raw()).collect(),
            fmt_pass: true,
            clippy_pass: true,
            test_pass: true,
            backend_kind: ExecutionBackendKind::Host,
            duration_ms: 0,
            seed: None,
            cache_mode: CacheMode::Unknown,
            network_available: None,
            timing_admissible: false,
        }
    }

    const ALL: [CheckKind; 3] = [CheckKind::Fmt, CheckKind::Clippy, CheckKind::Test];

    /// M1: per-side `checks_ran` comes only from engine-reported executed
    /// check outcomes, never from pass flags or diffs.
    #[test]
    fn side_checks_ran_requires_complete_engine_reported_outcomes() {
        let full = |side| trial(side, true, &ALL, 3);
        assert!(side_checks_ran(
            &[full(TrialSide::Baseline)],
            TrialSide::Baseline
        ));
        // No trial for the side: not ran (patched side absent).
        assert!(!side_checks_ran(
            &[full(TrialSide::Baseline)],
            TrialSide::Patched
        ));
        assert!(!side_checks_ran(&[], TrialSide::Baseline));
        // Incomplete trial.
        assert!(!side_checks_ran(
            &[trial(TrialSide::Patched, false, &ALL, 3)],
            TrialSide::Patched
        ));
        // Missing a check kind / duplicate kind.
        assert!(!side_checks_ran(
            &[trial(
                TrialSide::Patched,
                true,
                &[CheckKind::Fmt, CheckKind::Clippy],
                2
            )],
            TrialSide::Patched
        ));
        assert!(!side_checks_ran(
            &[trial(
                TrialSide::Patched,
                true,
                &[CheckKind::Fmt, CheckKind::Fmt, CheckKind::Test],
                3
            )],
            TrialSide::Patched
        ));
        // A command without a physical output.
        let mut missing_raw = full(TrialSide::Patched);
        missing_raw.raw_command_outputs[1] = None;
        assert!(!side_checks_ran(&[missing_raw], TrialSide::Patched));
        // Cargo exited and the output parsed, but rustc was never executed.
        for marker in TOOLCHAIN_SPAWN_FAILURE_MARKERS {
            let mut spawn_failed = full(TrialSide::Patched);
            if let Some(output) = spawn_failed.raw_command_outputs[2].as_mut() {
                output.exit_code = 101;
                output.stderr = format!("error: could not compile: {marker} / os error 1");
            }
            assert!(
                !side_checks_ran(&[spawn_failed], TrialSide::Patched),
                "{marker}"
            );
        }
        // Killed by a signal (no exit status): not ran.
        let mut signalled = full(TrialSide::Baseline);
        if let Some(output) = signalled.raw_command_outputs[1].as_mut() {
            output.exit_code = SIGNALLED_EXIT_CODE;
        }
        assert!(!side_checks_ran(&[signalled], TrialSide::Baseline));
        // One good and one bad trial on the same side: not ran.
        assert!(!side_checks_ran(
            &[
                full(TrialSide::Baseline),
                trial(TrialSide::Baseline, false, &ALL, 3)
            ],
            TrialSide::Baseline
        ));
    }
}
