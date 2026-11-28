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
//! `create_new` before execution so a second invocation is refused.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use forge_engine::{
    select_backend, CargoAdapter, ExperimentConfig, ForgeConfig, PairedExperimentRunner,
    ProjectAdapter, StructuredPatch,
};
use serde::{Deserialize, Serialize};

/// Exact schema identifier of the staged intent.
pub const FORGE_EXECUTOR_INTENT_SCHEMA_V1: &str = "forge-pilot.forge-executor-intent/v1";
/// Exact schema identifier of the result record.
pub const FORGE_EXECUTOR_RESULT_SCHEMA_V1: &str = "forge-pilot.forge-executor-result/v1";
/// File name of the staged intent inside the staged-input root.
pub const FORGE_EXECUTOR_INTENT_FILE: &str = "intent.json";
/// File name of the single result record inside the scratch root.
pub const FORGE_EXECUTOR_RESULT_FILE: &str = "forge-result.json";
/// Upper bound on the intent file. Larger inputs are refused unread.
pub const MAX_INTENT_BYTES: u64 = 4 * 1024 * 1024;

/// Typed executor refusals. Every variant is decided before or instead of an
/// effect except [`ForgeExecutorError::Experiment`].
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
    #[error("fixture is not a supported Cargo project")]
    UnsupportedFixture,
    #[error("result file already exists; this intent was already executed")]
    AlreadyExecuted,
    #[error("paired experiment failed: {0}")]
    Experiment(String),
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
            Self::UnsupportedFixture => "unsupported_fixture",
            Self::AlreadyExecuted => "already_executed",
            Self::Experiment(..) => "experiment",
            Self::Io(..) => "io",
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
    /// `completed` or `failed`.
    pub status: String,
    pub run_id: Option<String>,
    pub improvements: Option<u32>,
    pub regressions: Option<u32>,
    pub error_kind: Option<String>,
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

fn write_result(
    mut file: std::fs::File,
    result: &ForgeExecutorResultV1,
) -> Result<(), ForgeExecutorError> {
    let bytes = serde_json::to_vec(result)
        .map_err(|error| ForgeExecutorError::IntentMalformed(error.to_string()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Code-fixed engine configuration: host backend (the outer native sandbox is
/// the containment), default policy. Never caller-selectable.
fn executor_forge_config() -> ForgeConfig {
    ForgeConfig {
        execution_backend_preference: "host".into(),
        ..ForgeConfig::default()
    }
}

async fn run_experiment(
    fixture: &Path,
    patch: &StructuredPatch,
) -> Result<forge_engine::ExperimentResult, ForgeExecutorError> {
    let config = executor_forge_config();
    if !CargoAdapter::detect(fixture) {
        return Err(ForgeExecutorError::UnsupportedFixture);
    }
    let backend = select_backend(&config)
        .map_err(|error| ForgeExecutorError::Experiment(error.to_string()))?;
    let adapter = CargoAdapter;
    let runner = PairedExperimentRunner::new(backend.as_ref(), &adapter, &config);
    runner
        .run(fixture, patch, &ExperimentConfig::default())
        .await
        .map_err(|error| ForgeExecutorError::Experiment(error.to_string()))
}

/// Execute one staged intent. Validation failures happen before the result
/// file is reserved and leave scratch untouched. After reservation, exactly
/// one result record is written whether the experiment completes or fails.
pub async fn execute(
    args: &ForgeExecutorArgs,
) -> Result<ForgeExecutorResultV1, ForgeExecutorError> {
    let (intent, fixture) = load_intent(&args.staged_input_root)?;
    let file = reserve_result(&args.scratch_root)?;
    let result = match run_experiment(&fixture, &intent.patch).await {
        Ok(experiment) => ForgeExecutorResultV1 {
            schema: FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
            request_id: intent.request_id.clone(),
            status: "completed".into(),
            run_id: Some(experiment.run_id),
            improvements: Some(experiment.diff.improvements),
            regressions: Some(experiment.diff.regressions),
            error_kind: None,
        },
        Err(error) => {
            let failed = ForgeExecutorResultV1 {
                schema: FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
                request_id: intent.request_id.clone(),
                status: "failed".into(),
                run_id: None,
                improvements: None,
                regressions: None,
                error_kind: Some(error.kind().into()),
            };
            write_result(file, &failed)?;
            return Err(error);
        }
    };
    write_result(file, &result)?;
    Ok(result)
}
