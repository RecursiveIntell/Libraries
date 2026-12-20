use aidens_app_kit::{AiDENsApp, AiDENsProfile};
use aidens_boundary_kit::{compile_json_boundary, parse_strict_json, validate_json_schema};
use aidens_capability_kit::truth;
use aidens_config::{load_config_file, AiDENsConfigV1, ProviderConfigV1};
use aidens_contracts::{
    current_artifact_family_registry, generated_artifact_id_from_material,
    generated_schema_documents, generated_schema_manifest, generated_schema_manifest_pretty_json,
    non_authoritative_text_display_digest, AgentPermitRuleV1, AgentSpecV1, AiDENsAppPlanV1,
    AiDENsCompiledPlanV1, AiDENsDoctorReportV1, AiDENsRunBudgetDeadlineV1, AiDENsRunBundleV2,
    AiDENsRunBundleV3, AiDENsRunEventLogDigestV1, AiDENsRunFailureClassV1,
    AiDENsRunFailureTaxonomyV1, AiDENsRunReplayNormalizationV1, AiDENsRunSupportTierEvidenceV1,
    ApprovalDecisionV1, ApprovalRequestV1, ArtifactId, BoundaryCompileRequestV1,
    CanonicalBackpointerV1, CanonicalToolSideEffectClass, CapabilityStateV1, CodexPacketInputV1,
    CodexPacketV1, CommandRunReportV1, CompletionAuditReportV1, ConfigApplyReportDraftV1,
    ConfigApplyReportV1, CrossPassTraceabilityMatrixV1, CrossPassTraceabilityRowV1,
    DisplayDigestV1, ExampleAppEntryV1, ExampleAppManifestV1, GateCommandResultV1,
    InstallSmokeReportV1, InstallSmokeStepV1, KnownLimitationV1, KnownLimitationsRegisterV1,
    MemoryModeV1, OperatorStatusReportV1, PassCompletionStateV1, PermitGrantV1, PermitUseReportV1,
    PlanRuntimeParityCheckKindV1, PlanRuntimeParityCheckV1, PlanRuntimeParityReportV1,
    ProviderBackendStatusV1, ProviderRouteKindV1, ProviderRouteReportV1, PublicDocFindingV1,
    RegressionDebtItemV1, RegressionDebtLedgerV1, ReleaseArtifactEntryV1, ReleaseArtifactKindV1,
    ReleaseArtifactManifestV1, ReleaseReadinessReportV1, ReleaseSurfaceStateV1, ReleaseSurfaceV1,
    ReportLevelV1, RuntimeCapabilityTruthV1, SandboxCapabilityTruthV1, SchemaCompatibilityCheckV1,
    SchemaCompatibilityModeV1, SchemaCompatibilityReportV1, SchemaPathCollisionFindingV1,
    StackAttemptId, StackContentDigest, StackTrialId, ToolExposureSetV1,
};
use aidens_daemon_kit::DaemonControllerV1;
use aidens_memory_kit::{
    memory_config_for_root, runtime_config_for_namespace, CanonicalMemoryAdapter,
};
use aidens_permit_kit::PermitPolicyV1;
use aidens_plan_kit::{assemble_execution_plan, ExecutionPlanAssemblyInputV1};
use aidens_provider_kit::{
    provider_backend_matrix, provider_readiness_for_spec, route_receipt_for_spec, ProviderSpecV1,
};
use aidens_receipts::{
    CanonicalEventLog, CanonicalEventLogConfig, RunBundleStore, RunBundleStoreConfig,
};
use aidens_runner::{PlanActVerifyLoopV1, PlanActVerifyLoopV1Output, PlanActVerifyOutcomeV1};
use aidens_tool_kit::{
    registry_from_enabled_bundles_with_web_provider_id, safe_coding_registry_for_current_dir,
    safe_coding_tool_declarations, web_tool_declarations, ToolDispatcher, ToolExposurePolicyV1,
    ToolInvocationError, ToolInvocationOutcome, ToolRegistryV1, WebSearchProvider,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

mod agent;
mod coding_agent;
mod doctor;
mod package;
mod scaffold;
mod schema;
mod support;
mod test_agent;

pub use agent::*;
pub use coding_agent::*;
use doctor::*;
pub use package::*;
pub use scaffold::*;
pub use schema::*;
use support::*;
pub use test_agent::*;

const TEST_AGENT_MOCK_RESPONSE_DELIMITER: &str = "\n---aidens-next-response---\n";
const TEST_AGENT_SEEDED_README: &str =
    "AiDENs canonical test agent fixture\nstatus: executable vertical slice\n";

/// Crates that exist only as scaffolds. All four starter profiles
/// (daemon, desktop, memory, research) were filled in, so none remain.
const SCAFFOLD_ONLY_CRATES: &[(&str, &str)] = &[];

/// What each filled-in starter profile still does not claim. These are
/// reported as partial surfaces, not as deferred scaffolds.
const STARTER_PROFILE_LIMITS: &[(&str, &str)] = &[
    (
        "aidens-profile-daemon",
        "queue controls are available; no supervised unattended worker",
    ),
    (
        "aidens-profile-desktop",
        "the agent runner does not accept this profile yet; the aidens-desktop app inspects runs and decides approvals",
    ),
    (
        "aidens-profile-memory",
        "generic runs do not inject persistent memory; canonical semantic-memory owns truth",
    ),
    (
        "aidens-profile-research",
        "Keenable web search and fetch are on (Keenable is the default web provider; tools.web_provider selects another) but every call needs a permit scoped to the provider endpoint, api.keenable.ai for Keenable; queries leave the machine; results are leads, not verified citations",
    ),
];

#[derive(Debug, Parser)]
#[command(name = "aidens")]
#[command(about = "AiDENs app-construction CLI")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    Plan {
        #[command(subcommand)]
        command: PlanCommand,
    },
    Doctor {
        #[arg(long)]
        config: Option<String>,
    },
    Status {
        #[arg(long)]
        config: Option<String>,
    },
    CheckConfig {
        file: Option<String>,
    },
    ListTools,
    InspectTools {
        #[arg(long)]
        config: Option<String>,
    },
    Tools {
        #[command(subcommand)]
        command: ToolsCommand,
    },
    Permit {
        #[command(subcommand)]
        command: PermitCommand,
    },
    Permits {
        #[command(subcommand)]
        command: PermitCommand,
    },
    Receipts {
        #[command(subcommand)]
        command: EventLogCommand,
    },
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },
    Boundary {
        #[command(subcommand)]
        command: BoundaryCommand,
    },
    View {
        #[command(subcommand)]
        command: ViewCommand,
    },
    Schemas {
        #[command(subcommand)]
        command: SchemasCommand,
    },
    Coding {
        #[command(subcommand)]
        command: CodingCommand,
    },
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    Queue {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    Package {
        #[command(subcommand)]
        command: PackageCommand,
    },
    ListCapabilities,
    ProviderCheck {
        #[arg(long)]
        config: Option<String>,
        file: Option<String>,
    },
    Run {
        #[arg(long)]
        config: Option<String>,
        /// Native tool-calling probe receipt (JSON) for the configured Ollama model.
        #[arg(long)]
        probe_receipt: Option<String>,
        /// Embedder for run-path memory grounding. `mock` is exact-text only
        /// and is labelled as such in the receipts.
        #[arg(long, value_enum, default_value_t = MemoryEmbedderArg::Ollama)]
        memory_embedder: MemoryEmbedderArg,
        /// Permit grants (PermitGrantV1 or approved ApprovalDecisionV1 JSON).
        /// Same semantics as `agent run --permit-json`. Without it, side-effect
        /// and network tools stay blocked (D-G4).
        #[arg(long)]
        permit_json: Option<String>,
        /// Append-only revocation records (PermitRevocationV1 JSON array), as
        /// produced by `permit revoke`. A revoked grant is refused even if it
        /// is still inside its expiry (D-G4).
        #[arg(long)]
        revocation_json: Option<String>,
        prompt: Vec<String>,
    },
    RunTestAgent {
        config: String,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    RunCodingAgent {
        config: String,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        permit_json: Option<String>,
    },
    InspectRun {
        dir: String,
    },
    /// Create a source-based scaffold. Set AIDENS_SOURCE_DIR when your checkout moved.
    New {
        profile: String,
        destination: String,
        /// Generate the app wired to this local Ollama model instead of the
        /// mock fixture / disabled provider.
        #[arg(long)]
        ollama_model: Option<String>,
        /// Loopback Ollama endpoint (default http://127.0.0.1:11434).
        #[arg(long, requires = "ollama_model")]
        ollama_base_url: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    List,
    Explain { profile: String },
}

#[derive(Debug, Subcommand)]
pub enum PlanCommand {
    Validate {
        #[arg(long)]
        config: String,
    },
    Compile {
        #[arg(long)]
        config: String,
        #[arg(long)]
        out: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ToolsCommand {
    List,
    Inspect {
        #[arg(long)]
        config: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PermitCommand {
    Inspect,
    Request {
        #[arg(long)]
        tool_id: String,
        #[arg(long)]
        risk: String,
        #[arg(long, default_value = ".")]
        sandbox_root: String,
    },
    Approve {
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        tool_id: String,
        #[arg(long)]
        risk: String,
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long, default_value = "operator")]
        decided_by: String,
    },
    Deny {
        #[arg(long)]
        request_id: String,
        #[arg(long, default_value = "operator")]
        decided_by: String,
        #[arg(long, default_value = "operator-denied")]
        reason: String,
    },
    Revoke {
        #[arg(long)]
        permit_id: String,
        #[arg(long)]
        tool_id: String,
        #[arg(long)]
        risk: String,
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long, default_value = "operator-revoked")]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    Status {
        #[arg(long)]
        config: Option<String>,
        #[arg(long)]
        store: Option<String>,
    },
    SeamFixture {
        #[arg(long)]
        out: Option<String>,
    },
    /// Durable, operator-owned memory root. Non-authoritative `add_fact`.
    /// Give `--root` and `--ns`, or `--config` to use the app's
    /// `[memory].store_root` and its app id as the namespace (the same
    /// target `aidens run --config` reads).
    Add {
        #[arg(long, required_unless_present = "config")]
        root: Option<String>,
        #[arg(long, value_enum, default_value_t = MemoryEmbedderArg::Ollama)]
        embedder: MemoryEmbedderArg,
        #[arg(long, required_unless_present = "config")]
        ns: Option<String>,
        /// App config file; supplies the root and namespace.
        #[arg(long, conflicts_with_all = ["root", "ns"])]
        config: Option<String>,
        content: String,
    },
    /// Namespace-scoped search over the durable root.
    Search {
        #[arg(long, required_unless_present = "config")]
        root: Option<String>,
        #[arg(long, value_enum, default_value_t = MemoryEmbedderArg::Ollama)]
        embedder: MemoryEmbedderArg,
        #[arg(long, required_unless_present = "config")]
        ns: Option<String>,
        /// App config file; supplies the root and namespace.
        #[arg(long, conflicts_with_all = ["root", "ns"])]
        config: Option<String>,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        query: String,
    },
    /// Valid-time query. Plain add_fact rows are returned but disclosed as
    /// degraded (temporal-downgrade); they are never presented as exact.
    AsOf {
        #[arg(long)]
        root: String,
        #[arg(long, value_enum, default_value_t = MemoryEmbedderArg::Ollama)]
        embedder: MemoryEmbedderArg,
        #[arg(long)]
        ns: String,
        #[arg(long = "valid-at")]
        valid_at: String,
        #[arg(long = "recorded-before")]
        recorded_before: String,
        query: String,
    },
    /// Governed supersede. Refused: AiDENs cannot mint an owner permit.
    Supersede {
        #[arg(long)]
        root: String,
        #[arg(long, value_enum, default_value_t = MemoryEmbedderArg::Ollama)]
        embedder: MemoryEmbedderArg,
        #[arg(long)]
        ns: String,
        #[arg(long = "fact-id")]
        fact_id: String,
        content: String,
    },
}

/// Explicit embedder choice. Default is production Ollama nomic-embed-text;
/// `mock` is identity/count-only and must be named explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum MemoryEmbedderArg {
    Ollama,
    Mock,
}

#[derive(Debug, Subcommand)]
pub enum EventLogCommand {
    List {
        #[arg(long)]
        store: Option<String>,
        #[arg(long)]
        config: Option<String>,
    },
    Inspect {
        #[arg(long)]
        store: Option<String>,
        #[arg(long)]
        config: Option<String>,
        #[arg(long)]
        receipt_id: String,
    },
    Export {
        #[arg(long)]
        store: Option<String>,
        #[arg(long)]
        config: Option<String>,
    },
    VerifyDigest {
        #[arg(long)]
        store: Option<String>,
        #[arg(long)]
        config: Option<String>,
        #[arg(long)]
        receipt_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BoundaryCommand {
    Compile {
        #[arg(long)]
        input: String,
        #[arg(long)]
        schema: Option<String>,
        #[arg(long = "treatment-field")]
        treatment_fields: Vec<String>,
        #[arg(long)]
        hard_fail_treatment_change: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ViewCommand {
    Query {
        #[arg(long)]
        memory_store: String,
        #[arg(long, default_value = "temporal")]
        view_mode: String,
        #[arg(long)]
        query: String,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        predicate: Option<String>,
        #[arg(long)]
        valid_at: Option<DateTime<Utc>>,
        #[arg(long)]
        recorded_at: Option<DateTime<Utc>>,
        #[arg(long = "alias")]
        aliases: Vec<String>,
        #[arg(long)]
        allow_alias_expansion: bool,
        #[arg(long)]
        allow_timeless_fallback: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SchemasCommand {
    Generate {
        #[arg(long, default_value = "schemas")]
        out: String,
    },
    Check {
        #[arg(long, default_value = "schemas")]
        root: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CodingCommand {
    RepoRead {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long)]
        path: String,
    },
    RepoList {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long, default_value = ".")]
        path: String,
    },
    RepoSearch {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long)]
        query: String,
        #[arg(long, default_value = ".")]
        path: String,
    },
    PatchPropose {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        diff: String,
    },
    PatchApply {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long)]
        diff: String,
        #[arg(long)]
        permit_json: String,
    },
    RunChecks {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        #[arg(long)]
        command: String,
        #[arg(long)]
        permit_json: String,
    },
    /// Validate a patch through the verdict-revalidation owner. Default
    /// `--execution refuse` runs nothing. `--execution container` needs a
    /// usable container runtime and otherwise fails closed.
    PatchVerify {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
        /// Path to a file containing the raw patch JSON.
        #[arg(long)]
        patch_file: String,
        #[arg(long, default_value = "refuse")]
        execution: String,
        /// Container image for `--execution container`. Required there; never defaulted.
        #[arg(long, default_value = "")]
        container_image: String,
        #[arg(long)]
        permit_json: String,
    },
    SandboxTruth {
        #[arg(long, default_value = ".")]
        sandbox_root: String,
    },
    CodexPacket {
        #[arg(long, default_value = "P10")]
        current_pass: String,
        #[arg(long, default_value = "P11")]
        next_pass: String,
        #[arg(long)]
        issue: String,
        #[arg(long = "source")]
        source_map: Vec<String>,
        #[arg(long = "changed")]
        changed_files: Vec<String>,
        #[arg(long = "command-receipt")]
        command_receipts: Vec<String>,
        #[arg(long = "receipt-id")]
        receipt_ids: Vec<String>,
        #[arg(long = "blocker")]
        blockers: Vec<String>,
        #[arg(long = "note")]
        notes: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    Validate {
        #[arg(long)]
        spec: String,
    },
    Doctor {
        #[arg(long)]
        spec: String,
    },
    Run(Box<AgentRunArgsV1>),
    Inspect {
        #[arg(long)]
        run: String,
    },
    New {
        #[arg(long, default_value = "local-coding")]
        template: String,
        #[arg(long)]
        out: String,
    },
}

/// Arguments of `agent run`. Boxed in the enum so the subcommand enum stays
/// uniformly sized (clippy::large_enum_variant). The clap flags are unchanged.
#[derive(Debug, clap::Args)]
pub struct AgentRunArgsV1 {
    #[arg(long)]
    pub spec: String,
    #[arg(long)]
    pub task: String,
    #[arg(long)]
    pub out: String,
    #[arg(long)]
    pub sandbox_root: Option<String>,
    #[arg(long)]
    pub permit_json: Option<String>,
    #[arg(long)]
    pub mock_response: Option<String>,
    /// Operator-owned durable memory root for canonical-seam grounding.
    #[arg(long)]
    pub memory_store_root: Option<String>,
    /// Explicit local Ollama model for a `provider = local` spec (G5, D-G2).
    /// Requires --ollama-base-url. Never guessed; no mock substitution.
    #[arg(long, requires = "ollama_base_url")]
    pub ollama_model: Option<String>,
    /// Explicit Ollama base URL, e.g. http://127.0.0.1:11434.
    #[arg(long, requires = "ollama_model")]
    pub ollama_base_url: Option<String>,
    /// Native tool-calling probe receipt for --ollama-model (JSON).
    #[arg(long, requires = "ollama_model")]
    pub probe_receipt: Option<String>,
    /// Append-only revocation records (PermitRevocationV1 JSON array).
    #[arg(long)]
    pub revocation_json: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    Namespace {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
    },
    Schedule {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long)]
        schedule_id: String,
        #[arg(long)]
        occurrence_key: String,
        #[arg(long)]
        due_at: DateTime<Utc>,
        #[arg(long)]
        payload: String,
        #[arg(long, default_value = "read-only")]
        risk: String,
    },
    /// Enqueue the runs of a recurring schedule that are due since `--since`.
    Recurring {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        /// RecurringScheduleV1 as JSON or a path to a JSON file.
        #[arg(long)]
        schedule: String,
        /// Exclusive start of the window, usually the last time this ran.
        #[arg(long)]
        since: DateTime<Utc>,
        /// Inclusive end of the window; defaults to the current time.
        #[arg(long)]
        now: Option<DateTime<Utc>>,
        #[arg(long)]
        payload: String,
        #[arg(long, default_value = "read-only")]
        risk: String,
    },
    Wake {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long)]
        source: String,
        #[arg(long)]
        signal_key: String,
        #[arg(long)]
        payload: String,
        #[arg(long, default_value = "read-only")]
        risk: String,
    },
    List {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
    },
    Lease {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long, default_value_t = 300)]
        ttl_seconds: i64,
    },
    Cancel {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long)]
        job_id: String,
        #[arg(long, default_value = "operator-cancelled")]
        reason: String,
    },
    SafeMode {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long)]
        enabled: bool,
        #[arg(long, default_value = "operator-safe-mode")]
        reason: String,
    },
    Drain {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long, default_value = "operator-drain")]
        reason: String,
    },
    /// Run at most `--max-runs` queued jobs through the worker lifecycle.
    /// Risky jobs run only with a pre-issued `--permit-json` grant that
    /// carries an `expires_at` in the future and has not been revoked; a
    /// grant with no expiry is refused for unattended work. The demo effect
    /// appends one receipt line per job to `--effect-log`.
    Tick {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "default")]
        name: String,
        #[arg(long, default_value = "daemon")]
        owner: String,
        #[arg(long, default_value_t = 60)]
        ttl_seconds: i64,
        #[arg(long, default_value_t = 1)]
        max_runs: u32,
        #[arg(long)]
        permit_json: Option<String>,
        #[arg(long)]
        effect_log: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum PackageCommand {
    Examples {
        #[arg(long, default_value = ".")]
        root: String,
    },
    /// Exercise checkout scaffolding and an example config without claiming installation.
    SourceSmoke {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "examples/aidens.mock.toml")]
        config: String,
        #[arg(long)]
        include_verify: bool,
    },
    /// Report install evidence, failing closed when a clean install has not run.
    InstallSmoke {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "examples/aidens.mock.toml")]
        config: String,
        #[arg(long)]
        include_verify: bool,
    },
    Readiness {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "examples/aidens.mock.toml")]
        config: String,
        #[arg(long)]
        include_verify: bool,
    },
    CompletionAudit {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "examples/aidens.mock.toml")]
        config: String,
        #[arg(long = "gate-result")]
        gate_results: Vec<String>,
    },
}

pub fn run(cli: Cli) -> Result<String> {
    match cli.command {
        Command::Profile { command } => match command {
            ProfileCommand::List => profile_list(),
            ProfileCommand::Explain { profile } => profile_explain(&profile),
        },
        Command::Plan { command } => match command {
            PlanCommand::Validate { config } => plan_validate(&config),
            PlanCommand::Compile { config, out } => plan_compile(&config, &out),
        },
        Command::Doctor { config } => doctor(config),
        Command::Status { config } => status(config),
        Command::CheckConfig { file } => check_config(file),
        Command::ListTools => list_tools(),
        Command::InspectTools { config } => inspect_tools(config),
        Command::Tools { command } => tools_command(command),
        Command::Permit { command } => permit_command(command),
        Command::Permits { command } => permit_command(command),
        Command::Receipts { command } => receipts_command(command),
        Command::Memory { command } => memory_command(command),
        Command::Boundary { command } => boundary_command(command),
        Command::View { command } => view_command(command),
        Command::Schemas { command } => schemas_command(command),
        Command::Coding { command } => coding_command(command),
        Command::Daemon { command } => daemon_command(command),
        Command::Queue { command } => daemon_command(command),
        Command::Package { command } => package_command(command),
        Command::Agent { command } => agent_command(command),
        Command::ListCapabilities => list_capabilities(),
        Command::ProviderCheck { config, file } => provider_check(config.or(file)),
        Command::Run {
            config,
            probe_receipt,
            memory_embedder,
            permit_json,
            revocation_json,
            prompt,
        } => {
            let revocations = revocation_json
                .as_deref()
                .map(revocations_from_json)
                .transpose()?
                .unwrap_or_default();
            run_once_with_options(
                config,
                prompt,
                RunOnceOptions {
                    permit_json,
                    revocations: Some(revocations),
                    web_provider: None,
                    probe_receipt,
                    memory_mock_embedder: matches!(memory_embedder, MemoryEmbedderArg::Mock),
                },
            )
        }
        Command::RunTestAgent {
            config,
            prompt,
            out,
        } => run_test_agent_command(&config, prompt, out),
        Command::RunCodingAgent {
            config,
            out,
            permit_json,
        } => run_coding_agent_command(&config, out, permit_json),
        Command::InspectRun { dir } => inspect_run_bundle_command(&dir),
        Command::New {
            profile,
            destination,
            ollama_model,
            ollama_base_url,
        } => new_app_with_model(
            &profile,
            &destination,
            ollama_model.map(|model| ScaffoldModelV1 {
                model,
                base_url: ollama_base_url
                    .unwrap_or_else(|| SCAFFOLD_DEFAULT_OLLAMA_BASE_URL.to_string()),
            }),
        ),
    }
}

pub fn profile_list() -> Result<String> {
    Ok(AiDENsProfile::all()
        .into_iter()
        .map(|profile| format!("{}\t{}", profile.id(), profile.product_surface_status()))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub fn profile_explain(profile: &str) -> Result<String> {
    let profile = parse_profile(profile)?;
    let plan = profile.expand(profile.id())?;
    Ok(format!(
        "{}\nStatus: {} ({})\n{}\nEnabled tool bundles: {:?}\nDisabled by default: {:?}",
        plan.human_summary(),
        profile.product_surface_status(),
        profile.product_surface_note(),
        plan.risk_summary(),
        plan.enabled_tool_bundles,
        plan.disabled_tool_bundles
    ))
}

pub fn plan_validate(config: &str) -> Result<String> {
    let loaded = load_plan_config_file(config)?;
    let plan = plan_from_config(&loaded.config)?;
    plan.validate().map_err(anyhow::Error::msg)?;
    validate_plan_runtime_contract(&plan, &loaded.config)?;
    Ok(format!(
        "valid: {} profile={} provider={} source={}",
        plan.app_id, plan.profile_id, loaded.config.provider.kind, loaded.config_status
    ))
}

pub fn plan_compile(config: &str, out: &str) -> Result<String> {
    let loaded = load_plan_config_file(config)?;
    let compiled = compile_config_plan(&loaded.config_status, &loaded.config)?;
    if let Some(parent) = Path::new(out).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    std::fs::write(out, serde_json::to_string_pretty(&compiled)?)
        .with_context(|| format!("failed to write {out}"))?;
    Ok(format!(
        "compiled: {} -> {}",
        compiled.plan.app_id,
        Path::new(out).display()
    ))
}

pub fn doctor(config: Option<String>) -> Result<String> {
    let path = config.unwrap_or_else(|| "aidens.toml".into());
    let (config_status, cfg) = load_or_default_config(&path)?;
    ensure_profile_policy(&cfg)?;
    ensure_memory_store_policy(&cfg)?;
    let report = doctor_report_for_config(&config_status, &cfg);
    report_json_with_support_tiers(&report, support_tiers_from_doctor(&report))
}

pub fn status(config: Option<String>) -> Result<String> {
    let path = config.unwrap_or_else(|| "aidens.toml".into());
    let (config_status, cfg) = load_or_default_config(&path)?;
    ensure_profile_policy(&cfg)?;
    let doctor = doctor_report_for_config(&config_status, &cfg);
    let route = route_for_config(&cfg);
    let receipt_store_configured = receipt_store_root_for_config(&cfg, Path::new(&path)).is_some();
    let report = OperatorStatusReportV1::new(
        cfg.app_id.clone(),
        config_status,
        route.route_label,
        cfg.memory_mode.clone(),
        receipt_store_configured,
        doctor,
    );
    report_json_with_support_tiers(&report, support_tiers_from_doctor(&report.doctor))
}

pub fn check_config(file: Option<String>) -> Result<String> {
    let path = file.unwrap_or_else(|| "aidens.toml".into());
    let loaded = load_config_file(&path)?;
    ensure_profile_policy(&loaded.config)?;
    let redacted = loaded.config.redacted_json()?;
    Ok(format!(
        "AiDENs check-config: {}\n{}",
        loaded.path.display(),
        serde_json::to_string_pretty(&redacted)?
    ))
}

pub fn provider_check(config: Option<String>) -> Result<String> {
    let path = config.unwrap_or_else(|| "aidens.toml".into());
    let (config_status, cfg) = load_or_default_config(&path)?;
    ensure_profile_policy(&cfg)?;
    let spec = provider_spec_from_config(&cfg.provider);
    let readiness = provider_readiness_for_spec(&spec);
    let route = route_for_config(&cfg);
    let matrix = provider_backend_matrix();
    let backend = matrix.entry_for(&cfg.provider.kind);
    let provider_kind = backend
        .map(|entry| entry.provider_kind.clone())
        .unwrap_or_else(|| cfg.provider.kind.trim().to_ascii_lowercase());
    let backend_status = backend
        .map(|entry| entry.status.to_string())
        .unwrap_or_else(|| ProviderBackendStatusV1::Unsupported.to_string());
    let structured_output =
        backend.is_some_and(|entry| readiness.executable && entry.structured_output_executable);
    let chat_completion = readiness.executable;
    let streaming = backend.is_some_and(|entry| readiness.executable && entry.streaming_executable);
    let support_label = backend
        .map(|entry| provider_matrix_support_label(&entry.provider_kind, entry.status))
        .unwrap_or("unsupported");
    let support_tier = backend
        .map(|entry| provider_support_tier(&entry.provider_kind, entry.status))
        .unwrap_or("failed");

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "command": "provider-check",
        "config": config_status,
        "provider": provider_kind,
        "configured_provider": cfg.provider.kind,
        "model": cfg.provider.model,
        "configured": readiness.configured,
        "executable": readiness.executable,
        "chat_completion": chat_completion,
        "route": route.route_label,
        "native_tool_loop": route.native_tool_loop,
        "structured_output": structured_output,
        "streaming": streaming,
        "degraded": route.degraded,
        "backend_status": backend_status,
        "support_label": support_label,
        "support_tier": support_tier,
        "reason_codes": merged_reason_codes(readiness.reason_codes, route.reason_codes),
    }))?)
}

pub fn list_tools() -> Result<String> {
    let registry = safe_coding_registry_for_current_dir();
    let declarations = safe_coding_tool_declarations();
    let exposure = registry.plan_exposure_with_declarations(
        &ToolExposurePolicyV1::coding_agent_default(),
        declarations.clone(),
    );
    Ok(format!(
        "AiDENs list-tools\ndeclared: {:?}\nregistered: {:?}\nexecutable: {:?}\nexposed_this_turn: {:?}\nhidden_this_turn: {:?}\nblocked_this_turn: {:?}\ndeclared_but_not_registered: {:?}\nprovider_schema_tool_ids: {:?}",
        exposure.declared_tool_ids,
        exposure.registered_tool_ids,
        exposure.executable_tool_ids,
        exposure.exposed_tool_ids,
        exposure.hidden_tool_ids,
        exposure.blocked_tool_ids,
        registry.declared_not_registered_tool_ids(&declarations),
        exposure
            .provider_tool_schemas
            .iter()
            .map(|schema| schema.tool_id.clone())
            .collect::<Vec<_>>()
    ))
}

pub fn inspect_tools(config: Option<String>) -> Result<String> {
    let (config_status, cfg) = match config {
        Some(path) => load_or_default_config(&path)?,
        None => ("safe current-directory defaults".into(), {
            let mut cfg = AiDENsConfigV1::safe_default("aidens-cli");
            cfg.tools.sandbox_root = Some(".".into());
            cfg.tools.enabled_bundles = vec!["safe-coding".into()];
            cfg
        }),
    };
    ensure_profile_policy(&cfg)?;
    let registry = tool_registry_for_config(&cfg);
    let exposure = tool_exposure_for_config(&cfg);
    let declarations = tool_declarations_for_config(&cfg);
    let provider_schema_tool_ids = exposure
        .provider_tool_schemas
        .iter()
        .map(|schema| schema.tool_id.clone())
        .collect::<Vec<_>>();
    let requires_permit = exposure
        .decisions
        .iter()
        .filter(|decision| decision.permit_required)
        .map(|decision| decision.capability_id.clone())
        .collect::<Vec<_>>();
    let mut support_tiers = empty_support_tiers();
    let mut tool_capabilities = Vec::new();
    for decision in &exposure.decisions {
        let tool_id = &decision.capability_id;
        let support_tier = tool_support_tier(
            exposure.executable_tool_ids.contains(tool_id),
            exposure.exposed_tool_ids.contains(tool_id),
            exposure.hidden_tool_ids.contains(tool_id),
            exposure.blocked_tool_ids.contains(tool_id),
            decision.permit_required,
            registry.contains_tool_id(tool_id),
        );
        push_support_tier(&mut support_tiers, support_tier, tool_id.clone());
        tool_capabilities.push(serde_json::json!({
                "tool_id": tool_id,
                "declared": exposure.declared_tool_ids.contains(tool_id),
                "registered": exposure.registered_tool_ids.contains(tool_id),
                "executable": exposure.executable_tool_ids.contains(tool_id),
                "exposed_this_turn": exposure.exposed_tool_ids.contains(tool_id),
                "hidden_this_turn": exposure.hidden_tool_ids.contains(tool_id),
                "blocked_this_turn": exposure.blocked_tool_ids.contains(tool_id),
                "requires_permit": decision.permit_required,
                "provider_schema_tool_id": provider_schema_tool_ids.contains(tool_id),
                "support_tier": support_tier,
                "outcome": &decision.outcome,
                "reason_codes": &decision.reason_codes,
        }));
    }

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "command": "tools inspect",
        "config": config_status,
        "support_tiers": support_tiers,
        "declared": exposure.declared_tool_ids,
        "registered": exposure.registered_tool_ids,
        "executable": exposure.executable_tool_ids,
        "exposed_this_turn": exposure.exposed_tool_ids,
        "hidden_this_turn": exposure.hidden_tool_ids,
        "blocked_this_turn": exposure.blocked_tool_ids,
        "requires_permit": requires_permit,
        "provider_schema_tool_ids": provider_schema_tool_ids,
        "declared_but_not_registered": registry.declared_not_registered_tool_ids(&declarations),
        "tool_capabilities": tool_capabilities,
        "exposure": exposure,
    }))?)
}

pub fn tools_command(command: ToolsCommand) -> Result<String> {
    match command {
        ToolsCommand::List => list_tools(),
        ToolsCommand::Inspect { config } => inspect_tools(config),
    }
}

pub fn permit_command(command: PermitCommand) -> Result<String> {
    match command {
        PermitCommand::Inspect => Ok(serde_json::to_string_pretty(&serde_json::json!({
            "ledger": "stateless-cli-command",
            "active_permits": [],
            "reason_codes": ["persisted permit-use evidence is emitted through run receipts"]
        }))?),
        PermitCommand::Request {
            tool_id,
            risk,
            sandbox_root,
        } => {
            let request = ApprovalRequestV1::scoped(
                tool_id,
                parse_risk_class(&risk)?,
                sandbox_root,
                "side-effect tool requires explicit scoped permit",
            );
            Ok(serde_json::to_string_pretty(&request)?)
        }
        PermitCommand::Approve {
            request_id,
            tool_id,
            risk,
            sandbox_root,
            decided_by,
        } => {
            let risk = parse_risk_class(&risk)?;
            // Build the request with the owner, then approve it through the
            // owner's approve_request so the grant gets the bounded default
            // expiry (D-G4). The request ID must match its content, so it is
            // re-derived rather than trusted from the operator.
            let request = ApprovalRequestV1::scoped(
                tool_id,
                risk,
                sandbox_root,
                "side-effect tool requires explicit scoped permit",
            );
            let _ = request_id;
            // The operator's request ID must be the content-derived ID of the
            // request it names; a mismatch is refused, never silently replaced.
            if request.request_id.as_str() != request_id {
                bail!(
                    "permit approve refused: request id {request_id} does not match the content-derived request id {}",
                    request.request_id.as_str()
                );
            }
            let decision = PermitPolicyV1::default()
                .approve_request(&request, decided_by)
                .map_err(|error| anyhow!("permit approve refused: {error}"))?;
            Ok(serde_json::to_string_pretty(&decision)?)
        }
        PermitCommand::Deny {
            request_id,
            decided_by,
            reason,
        } => {
            let decision =
                ApprovalDecisionV1::denied(ArtifactId::new(request_id), decided_by, reason);
            Ok(serde_json::to_string_pretty(&decision)?)
        }
        PermitCommand::Revoke {
            permit_id,
            tool_id,
            risk,
            sandbox_root,
            reason,
        } => {
            let risk = parse_risk_class(&risk)?;
            // The revocation names a grant by its content-derived permit_id.
            // Rebuild that grant from the same fields and refuse a mismatch, so
            // an operator cannot revoke an ID that does not describe this scope.
            let grant = PermitGrantV1::scoped(
                risk.clone(),
                tool_id.clone(),
                sandbox_root.clone(),
                "operator".to_string(),
            );
            if grant.permit_id.as_str() != permit_id {
                bail!(
                    "permit revoke refused: permit id {permit_id} does not match scope {tool_id}/{risk}/{sandbox_root} ({})",
                    grant.permit_id.as_str()
                );
            }
            let revocation = aidens_permit_kit::PermitRevocationV1::for_grant(
                &grant,
                "operator",
                format!("operator-revoked:{reason}"),
                chrono::Utc::now(),
            );
            let receipt = PermitUseReportV1::denied(
                ArtifactId::new(permit_id),
                tool_id,
                risk,
                sandbox_root,
                format!("permit-revoked:{reason}"),
            );
            // Keep the top-level PermitUseReportV1 shape (existing contract),
            // and add the durable owner record under `revocation`.
            let mut value = serde_json::to_value(&receipt)?;
            if let serde_json::Value::Object(map) = &mut value {
                map.insert("revocation".into(), serde_json::to_value(&revocation)?);
            }
            Ok(serde_json::to_string_pretty(&value)?)
        }
    }
}

pub fn receipts_command(command: EventLogCommand) -> Result<String> {
    match command {
        EventLogCommand::List { store, config } => {
            let store = CanonicalEventLog::open(receipt_store_config_from_options(store, config)?)?;
            let records = store.list_records()?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "store": store.config(),
                "records": records
                    .iter()
                    .map(|record| serde_json::json!({
                        "receipt_id": record.receipt_id.clone(),
                        "owner_crate": record.owner_crate.clone(),
                        "schema_name": record.schema_name.clone(),
                        "content_digest": record.content_digest.clone(),
                        "recorded_at": record.recorded_at.clone(),
                    }))
                    .collect::<Vec<_>>(),
            }))?)
        }
        EventLogCommand::Inspect {
            store,
            config,
            receipt_id,
        } => {
            let store = CanonicalEventLog::open(receipt_store_config_from_options(store, config)?)?;
            Ok(serde_json::to_string_pretty(&store.inspect(&receipt_id)?)?)
        }
        EventLogCommand::Export { store, config } => {
            let store = CanonicalEventLog::open(receipt_store_config_from_options(store, config)?)?;
            Ok(serde_json::to_string_pretty(&store.list_records()?)?)
        }
        EventLogCommand::VerifyDigest {
            store,
            config,
            receipt_id,
        } => {
            let store = CanonicalEventLog::open(receipt_store_config_from_options(store, config)?)?;
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "receipt_id": receipt_id,
                "verified": store.verify_digest(&receipt_id)?,
            }))?)
        }
    }
}

pub fn memory_command(command: MemoryCommand) -> Result<String> {
    match command {
        MemoryCommand::Status { config, store } => {
            let (config_status, cfg, config_path) = match config {
                Some(path) => {
                    let loaded = load_config_file(&path)?;
                    (
                        format!("loaded {}", loaded.path.display()),
                        loaded.config,
                        loaded.path,
                    )
                }
                None => (
                    "safe current-directory defaults".into(),
                    AiDENsConfigV1::safe_default("aidens-cli"),
                    PathBuf::from("aidens.toml"),
                ),
            };
            let store_root = store.or_else(|| memory_store_root_for_config(&cfg, &config_path));
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "kind": "memory-status",
                "config": config_status,
                "memory_mode": cfg.memory_mode,
                "store_root": store_root,
                "canonical_owner": "semantic-memory",
                "runtime_owner": "knowledge-runtime",
                "truth": memory_truth_for_config(&cfg),
            }))?)
        }
        MemoryCommand::SeamFixture { out } => memory_seam_fixture_command(out),
        MemoryCommand::Add {
            root,
            embedder,
            ns,
            config,
            content,
        } => {
            let (root, ns) = memory_target(root, ns, config)?;
            memory_durable_add_command(&root, embedder, &ns, &content)
        }
        MemoryCommand::Search {
            root,
            embedder,
            ns,
            config,
            top_k,
            query,
        } => {
            let (root, ns) = memory_target(root, ns, config)?;
            memory_durable_search_command(&root, embedder, &ns, top_k, &query)
        }
        MemoryCommand::Supersede {
            root,
            embedder,
            ns,
            fact_id,
            content,
        } => memory_durable_supersede_command(&root, embedder, &ns, &fact_id, &content),
        MemoryCommand::AsOf {
            root,
            embedder,
            ns,
            valid_at,
            recorded_before,
            query,
        } => {
            memory_durable_as_of_command(&root, embedder, &ns, &valid_at, &recorded_before, &query)
        }
    }
}

fn memory_durable_as_of_command(
    root: &str,
    embedder: MemoryEmbedderArg,
    ns: &str,
    valid_at: &str,
    recorded_before: &str,
    query: &str,
) -> Result<String> {
    let store = aidens_memory_kit::durable::DurableMemoryStore::open(
        Path::new(root),
        durable_embedder(embedder),
    )
    .map_err(durable_error)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let out = runtime
        .block_on(async { store.as_of(ns, query, valid_at, recorded_before).await })
        .map_err(durable_error)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "kind": "memory-as-of",
        "namespace": ns,
        "query": query,
        "store_root": store.root().display().to_string(),
        "embedder": store.embedder().label(),
        "valid_at": out.valid_at,
        "recorded_at_or_before": out.recorded_at_or_before,
        "result_count": out.result_count,
        "results": out.results,
        "degraded": out.degraded,
        "degradation": out.degradation,
        "local_truth_store": false,
    }))?)
}

fn durable_embedder(embedder: MemoryEmbedderArg) -> aidens_memory_kit::durable::EmbedderChoiceV1 {
    match embedder {
        MemoryEmbedderArg::Ollama => {
            aidens_memory_kit::durable::EmbedderChoiceV1::ollama_nomic_default()
        }
        MemoryEmbedderArg::Mock => {
            aidens_memory_kit::durable::EmbedderChoiceV1::MockDeterministicNotSemantic {
                dimensions: 768,
            }
        }
    }
}

/// Resolve the durable root and namespace from explicit flags or from the
/// app config. Never guesses: with neither, it is a typed error.
fn memory_target(
    root: Option<String>,
    ns: Option<String>,
    config: Option<String>,
) -> Result<(String, String)> {
    match (root, ns, config) {
        (Some(root), Some(ns), None) => Ok((root, ns)),
        (None, None, Some(config)) => {
            let target = aidens_app_kit::memory_target_for_config(&config)?;
            Ok((target.store_root.display().to_string(), target.namespace))
        }
        _ => bail!("memory-target-ambiguous: give --root and --ns, or --config"),
    }
}

fn durable_error(error: aidens_memory_kit::durable::DurableMemoryError) -> anyhow::Error {
    anyhow!("{error}")
}

fn memory_durable_add_command(
    root: &str,
    embedder: MemoryEmbedderArg,
    ns: &str,
    content: &str,
) -> Result<String> {
    let store = aidens_memory_kit::durable::DurableMemoryStore::open(
        Path::new(root),
        durable_embedder(embedder),
    )
    .map_err(durable_error)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let fact_id = runtime
        .block_on(async { store.add_fact(ns, content, Some("aidens-cli")).await })
        .map_err(durable_error)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "kind": "memory-add",
        "fact_id": fact_id,
        "namespace": ns,
        "store_root": store.root().display().to_string(),
        "embedder": store.embedder().label(),
        "authority": "non-authoritative-add-fact",
        "local_truth_store": false,
    }))?)
}

fn memory_durable_search_command(
    root: &str,
    embedder: MemoryEmbedderArg,
    ns: &str,
    top_k: usize,
    query: &str,
) -> Result<String> {
    let store = aidens_memory_kit::durable::DurableMemoryStore::open(
        Path::new(root),
        durable_embedder(embedder),
    )
    .map_err(durable_error)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let hits = runtime
        .block_on(async { store.search(ns, query, top_k).await })
        .map_err(durable_error)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "kind": "memory-search",
        "namespace": ns,
        "query": query,
        "store_root": store.root().display().to_string(),
        "embedder": store.embedder().label(),
        "hit_count": hits.len(),
        "hits": hits,
        "local_truth_store": false,
    }))?)
}

fn memory_durable_supersede_command(
    root: &str,
    embedder: MemoryEmbedderArg,
    ns: &str,
    fact_id: &str,
    content: &str,
) -> Result<String> {
    let store = aidens_memory_kit::durable::DurableMemoryStore::open(
        Path::new(root),
        durable_embedder(embedder),
    )
    .map_err(durable_error)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(async { store.supersede(ns, fact_id, content).await });
    result.map_err(durable_error)
}

pub fn memory_seam_fixture_command(out: Option<String>) -> Result<String> {
    let out_dir = out
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/p24/memory-seam"));
    let out_dir = resolve_output_path(out_dir)?;
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("failed to create {}", out_dir.display()))?;
    let memory_root = out_dir.join("semantic-memory");
    let namespace = "p24-memory-fixture";
    let envelope = p24_memory_fixture_envelope(namespace)?;
    let batch = aidens_memory_kit::canonical_stack::transform_forge_export(&envelope)?;

    let runtime = tokio::runtime::Runtime::new()?;
    let adapter = CanonicalMemoryAdapter::open_with_mock_embedder(
        memory_config_for_root(&memory_root),
        runtime_config_for_namespace(namespace),
    )?;
    let import_result = runtime.block_on(async { adapter.import_forge_export(&envelope).await })?;
    let (query_results, query_trace) =
        runtime.block_on(async { adapter.query("canonical seam fixture", None).await })?;
    if query_results.is_empty() {
        bail!("memory seam fixture imported but knowledge-runtime query returned no results");
    }

    let envelope_path = out_dir.join("export-envelope-v3.json");
    let batch_path = out_dir.join("projection-import-batch-v3.json");
    let report_path = out_dir.join("memory-runtime-seam-report.json");
    write_json_file(&envelope_path, &envelope)?;
    write_json_file(&batch_path, &batch)?;
    let grounding_evidence = aidens_memory_kit::MemoryGroundingEvidenceV1::canonical_seam(
        "canonical-seam",
        "canonical seam fixture",
        query_results.len(),
        envelope.records.len(),
        format!("{:?}", query_trace.trace_ctx),
        Vec::new(),
        Vec::new(),
    );
    let report = serde_json::json!({
        "schema": "AiDENsMemoryRuntimeSeamEvidenceV1",
        "support_tier": "supported-local-fixture",
        "semantic_status": grounding_evidence.semantic_status,
        "local_truth_store": false,
        "grounding_evidence": grounding_evidence,
        "source_envelope_id": envelope.envelope_id,
        "export_schema_version": envelope.schema_version,
        "export_content_digest": envelope.content_digest,
        "bridge_batch_schema": batch.schema_version,
        "bridge_content_digest": batch.content_digest,
        "digest_preserved": envelope.content_digest == batch.content_digest,
        "backpointers": {
            "source_envelope_id": batch.source_envelope_id,
            "trace_ctx": batch.trace_ctx,
            "execution_context": batch.execution_context,
        },
        "import_result": import_result,
        "query": {
            "runtime_owner": "knowledge-runtime",
            "memory_owner": "semantic-memory",
            "query": "canonical seam fixture",
            "result_count": query_results.len(),
            "results": query_results,
            "trace": query_trace,
            "view_disclosure": {
                "view_mode": "semantic",
                "widening": "none",
                "degradation": []
            }
        },
        "artifacts": {
            "export_envelope_v3": envelope_path,
            "projection_import_batch_v3": batch_path,
            "memory_store": memory_root,
        },
        "canonical_owners": {
            "export": "semantic-memory-forge",
            "bridge": "forge-memory-bridge",
            "storage": "semantic-memory",
            "runtime": "knowledge-runtime"
        },
        "truth_boundary": "AiDENs emits local operator seam evidence only; memory truth remains canonical-owner delegated."
    });
    write_json_file(&report_path, &report)?;

    Ok(format!(
        "AiDENs memory seam fixture\noutput: {}\nreport: {}\nenvelope: {}\nbatch: {}\nquery_results: {}",
        out_dir.display(),
        report_path.display(),
        envelope_path.display(),
        batch_path.display(),
        report["query"]["result_count"]
    ))
}

fn p24_memory_fixture_envelope(
    namespace: &str,
) -> Result<aidens_memory_kit::canonical_stack::ExportEnvelopeV3> {
    use aidens_memory_kit::canonical_stack::{
        ClaimId, ClaimVersionId, EntityId, EnvelopeId, ExportClaim, ExportEnvelopeV2, ExportRecord,
        ScopeKey, TraceCtx, EXPORT_ENVELOPE_V2_SCHEMA,
    };

    let scope_key = ScopeKey::namespace_only(namespace);
    let claim = ExportClaim {
        claim_id: Some(ClaimId::new("claim:p24-memory-fixture")),
        claim_version_id: Some(ClaimVersionId::new("claim-version:p24-memory-fixture:v1")),
        subject_entity_id: EntityId::new("entity:p24-memory-fixture"),
        predicate: "has_status".into(),
        object_anchor: serde_json::json!("canonical seam fixture imported"),
        valid_from: Some("2026-05-03T00:00:00Z".into()),
        valid_to: None,
        confidence: 1.0,
        content: "P24 canonical seam fixture imported through forge-memory-bridge into semantic-memory and queried by knowledge-runtime".into(),
        projection_family: "p24_fixture".into(),
        supersedes_claim_id: None,
        supersedes_claim_version_id: None,
        metadata: Some(serde_json::json!({
            "kernel_semantics_v3": {
                "claim_family_id": "claim-family:p24-memory-fixture",
                "assertion_group_id": "assertion-group:p24-memory-fixture",
                "projection_visibility_class": "standard",
                "export_confidence_class": "verified"
            }
        })),
    };
    let records = vec![ExportRecord::Claim(claim)];
    let envelope = ExportEnvelopeV2 {
        envelope_id: EnvelopeId::new("envelope:p24-memory-fixture"),
        schema_version: EXPORT_ENVELOPE_V2_SCHEMA.into(),
        content_digest: ExportEnvelopeV2::compute_digest(
            "forge", &scope_key, &records, None, None,
        )?,
        source_authority: "forge".into(),
        scope_key,
        trace_ctx: Some(TraceCtx::generate()),
        exported_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        export_meta: None,
        evidence_bundle: None,
        records,
    };
    Ok(envelope.enrich_to_v3()?)
}

pub fn boundary_command(command: BoundaryCommand) -> Result<String> {
    match command {
        BoundaryCommand::Compile {
            input,
            schema,
            treatment_fields,
            hard_fail_treatment_change,
        } => {
            let mut request = BoundaryCompileRequestV1::new(input)
                .with_treatment_critical_fields(treatment_fields)
                .with_hard_fail_on_treatment_change(hard_fail_treatment_change);
            if let Some(schema) = schema {
                request =
                    request.with_schema(serde_json::from_str(&schema).with_context(|| {
                        "boundary compile --schema must be a JSON Schema object literal"
                    })?);
            }
            Ok(serde_json::to_string_pretty(&compile_json_boundary(
                request,
            ))?)
        }
    }
}

pub fn view_command(command: ViewCommand) -> Result<String> {
    match command {
        ViewCommand::Query {
            memory_store,
            view_mode,
            query,
            subject,
            predicate,
            valid_at,
            recorded_at,
            aliases,
            allow_alias_expansion,
            allow_timeless_fallback,
        } => {
            if subject.is_some()
                || predicate.is_some()
                || !aliases.is_empty()
                || allow_alias_expansion
                || allow_timeless_fallback
            {
                bail!(
                    "legacy AiDENs memory view filters were removed; query through the canonical semantic-memory/knowledge-runtime path"
                );
            }

            let adapter = CanonicalMemoryAdapter::open_with_mock_embedder(
                memory_config_for_root(memory_store),
                runtime_config_for_namespace("aidens"),
            )?;
            let runtime = tokio::runtime::Runtime::new()?;
            let (results, trace) = match (valid_at, recorded_at) {
                (Some(valid_at), Some(recorded_at)) => {
                    let valid_at = valid_at.to_rfc3339_opts(SecondsFormat::Secs, true);
                    let recorded_at = recorded_at.to_rfc3339_opts(SecondsFormat::Secs, true);
                    runtime.block_on(adapter.query_temporal(
                        &query,
                        None,
                        &valid_at,
                        &recorded_at,
                    ))?
                }
                (None, None) => runtime.block_on(adapter.query(&query, None))?,
                _ => bail!(
                    "canonical bitemporal view queries require both --valid-at and --recorded-at"
                ),
            };
            Ok(serde_json::to_string_pretty(&serde_json::json!({
                "kind": "canonical-runtime-view",
                "view_mode": view_mode,
                "canonical_owner": "knowledge-runtime",
                "memory_owner": "semantic-memory",
                "result_count": results.len(),
                "results": results,
                "trace": trace,
            }))?)
        }
    }
}

pub fn schemas_command(command: SchemasCommand) -> Result<String> {
    match command {
        SchemasCommand::Generate { out } => schemas_generate(&out),
        SchemasCommand::Check { root } => schemas_check(&root),
    }
}

pub fn coding_command(command: CodingCommand) -> Result<String> {
    match command {
        CodingCommand::RepoRead { sandbox_root, path } => invoke_coding_tool(
            &sandbox_root,
            PermitPolicyV1::default(),
            "aidens:repo-read:1",
            serde_json::json!({ "path": path }),
        ),
        CodingCommand::RepoList { sandbox_root, path } => invoke_coding_tool(
            &sandbox_root,
            PermitPolicyV1::default(),
            "aidens:repo-list:1",
            serde_json::json!({ "path": path }),
        ),
        CodingCommand::RepoSearch {
            sandbox_root,
            query,
            path,
        } => invoke_coding_tool(
            &sandbox_root,
            PermitPolicyV1::default(),
            "aidens:repo-search:1",
            serde_json::json!({ "query": query, "path": path }),
        ),
        CodingCommand::PatchPropose {
            sandbox_root,
            summary,
            diff,
        } => invoke_coding_tool(
            &sandbox_root,
            PermitPolicyV1::default(),
            "aidens:patch-propose:1",
            serde_json::json!({ "summary": summary, "diff": diff }),
        ),
        CodingCommand::PatchApply {
            sandbox_root,
            diff,
            permit_json,
        } => {
            let permit = permit_policy_from_json(&permit_json)?;
            invoke_coding_tool(
                &sandbox_root,
                permit,
                "aidens:patch-apply:1",
                serde_json::json!({ "diff": diff }),
            )
        }
        CodingCommand::RunChecks {
            sandbox_root,
            command,
            permit_json,
        } => {
            let permit = permit_policy_from_json(&permit_json)?;
            invoke_coding_tool(
                &sandbox_root,
                permit,
                "aidens:run-checks:1",
                serde_json::json!({ "command": command }),
            )
        }
        CodingCommand::PatchVerify {
            sandbox_root,
            patch_file,
            execution,
            container_image,
            permit_json,
        } => {
            let permit = permit_policy_from_json(&permit_json)?;
            let raw_patch = std::fs::read_to_string(&patch_file)
                .with_context(|| format!("reading patch file {patch_file}"))?;
            let verifier = patch_verifier_from_execution(&execution, &container_image)?;
            invoke_patch_verify(&sandbox_root, permit, verifier, &raw_patch)
        }
        CodingCommand::SandboxTruth { sandbox_root } => Ok(serde_json::to_string_pretty(
            &SandboxCapabilityTruthV1::coding_default(sandbox_root),
        )?),
        CodingCommand::CodexPacket {
            current_pass,
            next_pass,
            issue,
            source_map,
            changed_files,
            command_receipts,
            receipt_ids,
            blockers,
            notes,
        } => {
            let commands_run = command_receipts
                .iter()
                .map(|receipt| command_run_receipt_from_arg(receipt))
                .collect::<Result<Vec<_>>>()?;
            let packet = CodexPacketV1::new(CodexPacketInputV1 {
                current_pass,
                next_pass,
                issue,
                source_map,
                changed_files,
                commands_run,
                receipt_ids: receipt_ids.into_iter().map(ArtifactId::new).collect(),
                blockers,
                notes,
            });
            Ok(serde_json::to_string_pretty(&packet)?)
        }
    }
}

pub fn agent_command(command: AgentCommand) -> Result<String> {
    match command {
        AgentCommand::Validate { spec } => agent_validate_command(&spec),
        AgentCommand::Doctor { spec } => agent_doctor_command(&spec),
        AgentCommand::Run(args) => {
            let AgentRunArgsV1 {
                spec,
                task,
                out,
                sandbox_root,
                permit_json,
                mock_response,
                memory_store_root,
                ollama_model,
                ollama_base_url,
                probe_receipt,
                revocation_json,
            } = *args;
            let ollama = match (ollama_model, ollama_base_url) {
                (Some(model), Some(base_url)) => Some(AgentOllamaRouteV1 {
                    model,
                    base_url,
                    probe_receipt,
                }),
                _ => None,
            };
            let revocations = revocation_json
                .as_deref()
                .map(revocations_from_json)
                .transpose()?
                .unwrap_or_default();
            agent_run_with_options(
                &spec,
                &task,
                &out,
                AgentRunOptionsV1 {
                    sandbox_root,
                    permit_json,
                    mock_response,
                    memory_store_root,
                    ollama,
                    revocations,
                },
            )
        }
        AgentCommand::Inspect { run } => inspect_run_bundle_command(&run),
        AgentCommand::New { template, out } => agent_new_command(&template, &out),
    }
}

pub fn daemon_command(command: DaemonCommand) -> Result<String> {
    match command {
        DaemonCommand::Namespace { root, name, owner } => {
            let namespace = DaemonControllerV1::namespace(&root, name, owner);
            Ok(serde_json::to_string_pretty(&namespace)?)
        }
        DaemonCommand::Schedule {
            root,
            name,
            owner,
            schedule_id,
            occurrence_key,
            due_at,
            payload,
            risk,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            let outcome = daemon.enqueue_schedule_occurrence(
                schedule_id,
                occurrence_key,
                due_at,
                json_arg(&payload)?,
                parse_risk_class(&risk)?,
            )?;
            Ok(serde_json::to_string_pretty(&outcome)?)
        }
        DaemonCommand::Recurring {
            root,
            name,
            owner,
            schedule,
            since,
            now,
            payload,
            risk,
        } => {
            let schedule: aidens_daemon_kit::RecurringScheduleV1 =
                serde_json::from_value(json_arg(&schedule)?)
                    .context("--schedule is not a valid RecurringScheduleV1")?;
            let daemon = daemon_controller(&root, &name, &owner)?;
            let report = daemon.enqueue_due_recurring(
                &schedule,
                since,
                now.unwrap_or_else(Utc::now),
                json_arg(&payload)?,
                parse_risk_class(&risk)?,
            )?;
            Ok(serde_json::to_string_pretty(&report)?)
        }
        DaemonCommand::Wake {
            root,
            name,
            owner,
            source,
            signal_key,
            payload,
            risk,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            let outcome = daemon.enqueue_wake_signal(
                source,
                signal_key,
                json_arg(&payload)?,
                parse_risk_class(&risk)?,
            )?;
            Ok(serde_json::to_string_pretty(&outcome)?)
        }
        DaemonCommand::List { root, name, owner } => {
            let namespace = DaemonControllerV1::namespace(&root, name, owner);
            let daemon = DaemonControllerV1::open_read_only(&root, namespace)?;
            Ok(serde_json::to_string_pretty(&daemon.snapshot()?)?)
        }
        DaemonCommand::Lease {
            root,
            name,
            owner,
            ttl_seconds,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            Ok(serde_json::to_string_pretty(
                &daemon.acquire_next(owner, ttl_seconds)?,
            )?)
        }
        DaemonCommand::Cancel {
            root,
            name,
            owner,
            job_id,
            reason,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            Ok(serde_json::to_string_pretty(
                &daemon.cancel(&ArtifactId::new(job_id), reason)?,
            )?)
        }
        DaemonCommand::SafeMode {
            root,
            name,
            owner,
            enabled,
            reason,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            Ok(serde_json::to_string_pretty(
                &daemon.set_safe_mode(enabled, reason)?,
            )?)
        }
        DaemonCommand::Drain {
            root,
            name,
            owner,
            reason,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            Ok(serde_json::to_string_pretty(&daemon.drain(reason)?)?)
        }
        DaemonCommand::Tick {
            root,
            name,
            owner,
            ttl_seconds,
            max_runs,
            permit_json,
            effect_log,
        } => {
            let daemon = daemon_controller(&root, &name, &owner)?;
            let permits = match permit_json {
                Some(input) => permit_policy_from_json(&input)?,
                None => PermitPolicyV1::default(),
            };
            let mut budget = aidens_daemon_kit::WorkerBudgetV1 {
                remaining_runs: max_runs,
            };
            let mut effect = |job: &aidens_contracts::JobV1| {
                // Demo effect: one receipt line per job, appended to the log.
                let line = format!("effect job={} risk={:?}\n", job.job_id.as_str(), job.risk);
                match std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&effect_log)
                    .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()))
                {
                    Ok(()) => aidens_daemon_kit::EffectResultV1::Succeeded,
                    Err(error) => aidens_daemon_kit::EffectResultV1::Failed(format!(
                        "effect-log-write-failed: {error}"
                    )),
                }
            };
            let tick = daemon.tick(owner, ttl_seconds, &permits, &mut budget, &mut effect)?;
            Ok(serde_json::to_string_pretty(&format!("{tick:?}"))?)
        }
    }
}

fn daemon_controller(root: &str, name: &str, owner: &str) -> Result<DaemonControllerV1> {
    let namespace = DaemonControllerV1::namespace(root, name, owner);
    Ok(DaemonControllerV1::open(
        root,
        namespace,
        owner.to_string(),
    )?)
}

fn json_arg(input: &str) -> Result<serde_json::Value> {
    serde_json::from_str(input)
        .with_context(|| "expected JSON object/array/string/number for payload argument")
}

fn invoke_coding_tool(
    sandbox_root: &str,
    permit_policy: PermitPolicyV1,
    tool_id: &str,
    input: serde_json::Value,
) -> Result<String> {
    let registry = ToolRegistryV1::safe_coding_with_dispatchers(sandbox_root)?;
    let dispatcher = ToolDispatcher::new(registry).with_permit_policy(permit_policy);
    let runtime = tokio::runtime::Runtime::new()?;
    let output = runtime.block_on(async { dispatcher.invoke(tool_id, input).await })?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "output": output.output,
        "tool_invocation_receipt": output.receipt,
        "permit_use_receipt": output.permit_use_receipt,
    }))?)
}

/// Map the operator's `--execution` choice to a verifier. Only `refuse` and
/// `container` are accepted. There is no host option in the public CLI.
fn patch_verifier_from_execution(
    execution: &str,
    container_image: &str,
) -> Result<aidens_tool_kit::PatchVerifier> {
    match execution {
        "refuse" => Ok(aidens_tool_kit::PatchVerifier::refusing()),
        "container" => Ok(aidens_tool_kit::PatchVerifier::container(
            check_runner::BackendConfig {
                mode: "sealed_local".into(),
                execution_backend_preference: "container".into(),
                container_runtime_preference: "podman".into(),
                sealed_allow_host_backend: false,
                rust_image: container_image.to_string(),
                command_timeout_secs: 20,
                memory_limit: "512m".into(),
                cpu_limit: "1".into(),
            },
        )),
        other => bail!("--execution must be 'refuse' or 'container', got '{other}'"),
    }
}

fn invoke_patch_verify(
    sandbox_root: &str,
    permit_policy: PermitPolicyV1,
    verifier: aidens_tool_kit::PatchVerifier,
    raw_patch: &str,
) -> Result<String> {
    let mut registry = ToolRegistryV1::default();
    registry.register_patch_verify(sandbox_root, verifier)?;
    let dispatcher = ToolDispatcher::new(registry).with_permit_policy(permit_policy);
    let runtime = tokio::runtime::Runtime::new()?;
    let output = runtime.block_on(async {
        dispatcher
            .invoke(
                "aidens:patch-verify:1",
                serde_json::json!({ "raw_patch": raw_patch }),
            )
            .await
    })?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "output": output.output,
        "tool_invocation_receipt": output.receipt,
        "permit_use_receipt": output.permit_use_receipt,
    }))?)
}

fn permit_policy_from_json(input: &str) -> Result<PermitPolicyV1> {
    let value = parse_strict_json(input).context("failed strict-parse permit JSON")?;
    if let Ok(values) = serde_json::from_value::<Vec<serde_json::Value>>(value.clone()) {
        let mut policy = PermitPolicyV1::default();
        for value in values {
            if let Ok(grant) = serde_json::from_value::<PermitGrantV1>(value.clone()) {
                policy = policy.with_grant(grant);
            } else if let Ok(decision) = serde_json::from_value::<ApprovalDecisionV1>(value) {
                if let Some(grant) = decision.permit_grant {
                    policy = policy.with_grant(grant);
                } else {
                    bail!("approval decision array contains a denial");
                }
            } else {
                bail!("--permit-json array entries must be PermitGrantV1 or approved ApprovalDecisionV1 JSON");
            }
        }
        return Ok(policy);
    }
    if let Ok(grant) = serde_json::from_value::<PermitGrantV1>(value.clone()) {
        return Ok(PermitPolicyV1::default().with_grant(grant));
    }
    if let Ok(decision) = serde_json::from_value::<ApprovalDecisionV1>(value) {
        if let Some(grant) = decision.permit_grant {
            return Ok(PermitPolicyV1::default().with_grant(grant));
        }
        bail!("approval decision does not contain an approved permit grant");
    }
    bail!("--permit-json must be PermitGrantV1 or approved ApprovalDecisionV1 JSON")
}

fn command_run_receipt_from_arg(input: &str) -> Result<CommandRunReportV1> {
    if looks_like_json(input) {
        let value =
            parse_strict_json(input).context("failed strict-parse CommandRunReportV1 JSON")?;
        return serde_json::from_value::<CommandRunReportV1>(value)
            .with_context(|| "failed to decode CommandRunReportV1 JSON");
    }
    let raw = std::fs::read_to_string(input).with_context(|| {
        format!(
            "--command-receipt must be CommandRunReportV1 JSON or a readable file path: {input}"
        )
    })?;
    let value = parse_strict_json(&raw)
        .with_context(|| format!("failed strict-parse CommandRunReportV1 from {input}"))?;
    serde_json::from_value::<CommandRunReportV1>(value)
        .with_context(|| format!("failed to parse CommandRunReportV1 from {input}"))
}

fn looks_like_json(input: &str) -> bool {
    input
        .trim_start()
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '{' | '['))
}

/// Shared entry point for the `aidens-cli` and `aidens` binaries.
pub fn cli_main() -> Result<()> {
    let cli = <Cli as clap::Parser>::parse();
    println!("{}", run(cli)?);
    Ok(())
}

pub fn list_capabilities() -> Result<String> {
    let cfg = AiDENsConfigV1::safe_default("aidens-cli");
    let report = doctor_report_for_config("safe default", &cfg);
    Ok(serde_json::to_string_pretty(&report)?)
}

/// Everything `aidens run` can be given beyond the config file and prompt.
/// One options struct so provider probe (G2) and permit/revocation/web seams
/// (G4) share a single execution path instead of parallel entry points.
#[derive(Default)]
pub struct RunOnceOptions {
    pub permit_json: Option<String>,
    pub revocations: Option<Vec<aidens_permit_kit::PermitRevocationV1>>,
    pub web_provider: Option<Arc<dyn WebSearchProvider>>,
    pub probe_receipt: Option<String>,
    /// Run-path memory grounding with the exact-text mock embedder.
    pub memory_mock_embedder: bool,
}

/// `aidens run [--probe-receipt]` without permits.
pub fn run_once_command(
    config: Option<String>,
    probe_receipt: Option<String>,
    prompt: Vec<String>,
) -> Result<String> {
    run_once_with_options(
        config,
        prompt,
        RunOnceOptions {
            probe_receipt,
            ..RunOnceOptions::default()
        },
    )
}

/// `aidens run [--permit-json]`: the permit is parsed with the same strict
/// parser as `agent run` and handed to the runner's dispatcher (D-G4).
pub fn run_once_command_with_permit(
    config: Option<String>,
    prompt: Vec<String>,
    permit_json: Option<String>,
) -> Result<String> {
    run_once_with_web_provider(config, prompt, permit_json, None)
}

/// Full CLI surface of `aidens run`: permits, revocations and probe receipt.
pub fn run_once_command_full(
    config: Option<String>,
    prompt: Vec<String>,
    permit_json: Option<String>,
    revocation_json: Option<String>,
    probe_receipt: Option<String>,
) -> Result<String> {
    let revocations = revocation_json
        .as_deref()
        .map(revocations_from_json)
        .transpose()?
        .unwrap_or_default();
    run_once_with_options(
        config,
        prompt,
        RunOnceOptions {
            permit_json,
            revocations: Some(revocations),
            web_provider: None,
            probe_receipt,
            memory_mock_embedder: false,
        },
    )
}

/// `aidens run` with optional revocation records (D-G4).
pub fn run_once_command_with_revocations(
    config: Option<String>,
    prompt: Vec<String>,
    permit_json: Option<String>,
    revocation_json: Option<String>,
) -> Result<String> {
    run_once_command_full(config, prompt, permit_json, revocation_json, None)
}

/// Parse an append-only revocation array with the strict parser.
fn revocations_from_json(input: &str) -> Result<Vec<aidens_permit_kit::PermitRevocationV1>> {
    let value = parse_strict_json(input).context("failed strict-parse revocation JSON")?;
    serde_json::from_value(value)
        .context("--revocation-json must be an array of PermitRevocationV1 records")
}

/// Testable core of `aidens run`. `web_provider` replaces the config- or
/// environment-selected provider for the web tools; production callers pass
/// `None`. Tests pass a mock transport here so no live provider is contacted.
pub fn run_once_with_web_provider(
    config: Option<String>,
    prompt: Vec<String>,
    permit_json: Option<String>,
    web_provider: Option<Arc<dyn WebSearchProvider>>,
) -> Result<String> {
    run_once_with_options(
        config,
        prompt,
        RunOnceOptions {
            permit_json,
            web_provider,
            ..RunOnceOptions::default()
        },
    )
}

/// Testable core with revocation records. See [`run_once_with_web_provider`].
pub fn run_once_with_web_provider_and_revocations(
    config: Option<String>,
    prompt: Vec<String>,
    permit_json: Option<String>,
    revocations: Option<Vec<aidens_permit_kit::PermitRevocationV1>>,
    web_provider: Option<Arc<dyn WebSearchProvider>>,
) -> Result<String> {
    run_once_with_options(
        config,
        prompt,
        RunOnceOptions {
            permit_json,
            revocations,
            web_provider,
            probe_receipt: None,
            memory_mock_embedder: false,
        },
    )
}

/// The single implementation behind every `aidens run` entry point.
pub fn run_once_with_options(
    config: Option<String>,
    prompt: Vec<String>,
    options: RunOnceOptions,
) -> Result<String> {
    let prompt = prompt.join(" ");
    if prompt.trim().is_empty() {
        bail!("run requires a prompt")
    }
    let RunOnceOptions {
        permit_json,
        revocations,
        web_provider,
        probe_receipt,
        memory_mock_embedder,
    } = options;
    let mut permit_policy = permit_json
        .as_deref()
        .map(permit_policy_from_json)
        .transpose()?
        .unwrap_or_default();
    for revocation in revocations.unwrap_or_default() {
        permit_policy = permit_policy.with_revocation(revocation);
    }
    let path = config.unwrap_or_else(|| "aidens.toml".into());
    let probe = probe_receipt
        .as_deref()
        .map(|file| {
            let raw = std::fs::read_to_string(file)
                .with_context(|| format!("failed to read probe receipt {file}"))?;
            serde_json::from_str::<aidens_provider_kit::NativeToolProbeReceiptV1>(&raw)
                .with_context(|| format!("probe receipt {file} is not a NativeToolProbeReceiptV1"))
        })
        .transpose()?;
    let runtime = tokio::runtime::Runtime::new()?;
    let output = runtime.block_on(async {
        let mut builder = AiDENsApp::from_config(path).permit_policy(permit_policy);
        if let Some(receipt) = probe {
            builder = builder.native_tool_probe(receipt);
        }
        if let Some(provider) = web_provider {
            builder = builder.web_provider(provider);
        }
        if memory_mock_embedder {
            builder = builder.memory_mock_embedder_not_semantic();
        }
        let app = builder.build().await?;
        app.run_once(prompt).await
    })?;
    Ok(output.text)
}

struct PlanConfigLoadOutcome {
    config_status: String,
    config: AiDENsConfigV1,
}

fn load_plan_config_file(path: &str) -> Result<PlanConfigLoadOutcome> {
    match load_config_file(path) {
        Ok(loaded) => Ok(PlanConfigLoadOutcome {
            config_status: format!("loaded {}", loaded.path.display()),
            config: loaded.config,
        }),
        Err(config_error) => load_test_agent_plan_config(path)
            .with_context(|| format!("failed to load {path} as AiDENs config ({config_error})")),
    }
}

fn load_test_agent_plan_config(path: &str) -> Result<PlanConfigLoadOutcome> {
    let config_path = resolve_cli_path(path)?;
    let test_agent = load_test_agent_file(&config_path)?;
    let reference_root = test_agent_reference_root(&config_path)?;
    let agent_segment = receipt_store_segment(&test_agent.agent.name);
    let sandbox_root = test_agent
        .tools
        .sandbox_root
        .as_ref()
        .map(|root| resolve_against_root(root, &reference_root))
        .unwrap_or_else(|| {
            reference_root
                .join("target/p21/plan-sandbox")
                .join(&agent_segment)
        });
    let receipt_root = test_agent
        .receipts
        .store_root
        .as_ref()
        .map(|root| resolve_against_root(root, &reference_root))
        .unwrap_or_else(|| {
            reference_root
                .join("target/p21/plan-receipts")
                .join(&agent_segment)
        });
    let (config, fixture_path, _) = test_agent_effective_config(
        &config_path,
        &test_agent,
        &sandbox_root,
        &receipt_root,
        false,
    )?;
    Ok(PlanConfigLoadOutcome {
        config_status: format!(
            "loaded test-agent {} via fixture {}",
            config_path.display(),
            fixture_path.display()
        ),
        config,
    })
}

fn load_or_default_config(path: &str) -> Result<(String, AiDENsConfigV1)> {
    let path_ref = Path::new(path);
    if path_ref.exists() {
        let loaded = load_config_file(path_ref)?;
        Ok((format!("loaded {}", loaded.path.display()), loaded.config))
    } else {
        Ok((
            format!(
                "missing {}; using safe disabled defaults",
                path_ref.display()
            ),
            AiDENsConfigV1::safe_default("aidens-cli"),
        ))
    }
}

fn receipt_store_config_from_options(
    store: Option<String>,
    config: Option<String>,
) -> Result<CanonicalEventLogConfig> {
    if let Some(root) = store {
        return Ok(CanonicalEventLogConfig::for_root(root));
    }
    if let Some(config) = config {
        let loaded = load_config_file(&config)?;
        let root =
            receipt_store_root_for_config(&loaded.config, &loaded.path).ok_or_else(|| {
                anyhow::anyhow!(
                    "receipt-store-not-configured: receipt_level=minimal and no --store override"
                )
            })?;
        return Ok(CanonicalEventLogConfig::for_root(root));
    }
    Ok(CanonicalEventLogConfig::for_root(
        "target/aidens-receipts/aidens-cli",
    ))
}

fn receipt_store_truth_for_config(cfg: &AiDENsConfigV1) -> RuntimeCapabilityTruthV1 {
    if let Some(root) = cfg
        .receipts
        .store_root
        .clone()
        .or_else(|| default_receipt_store_root(&cfg.app_id, &cfg.receipt_level))
    {
        return truth(
            "receipts:canonical-log",
            vec![
                CapabilityStateV1::Configured,
                CapabilityStateV1::Available,
                CapabilityStateV1::Healthy,
            ],
            Some(format!(
                "append-only canonical receipt/report log; root={root}; receipt_level={}",
                cfg.receipt_level
            )),
        );
    }
    truth(
        "receipts:minimal-no-durable-store",
        vec![CapabilityStateV1::Configured, CapabilityStateV1::Disabled],
        Some("receipt_level=minimal; no durable store configured".into()),
    )
}

fn receipt_store_root_for_config(cfg: &AiDENsConfigV1, config_path: &Path) -> Option<String> {
    let Some(root) = cfg.receipts.store_root.clone() else {
        return default_receipt_store_root(&cfg.app_id, &cfg.receipt_level);
    };
    let path = PathBuf::from(root);
    if path.is_absolute() {
        return Some(path.display().to_string());
    }
    Some(
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
            .display()
            .to_string(),
    )
}

fn memory_store_root_for_config(cfg: &AiDENsConfigV1, config_path: &Path) -> Option<String> {
    let root = cfg.memory.store_root.clone()?;
    let path = PathBuf::from(root);
    if path.is_absolute() {
        return Some(path.display().to_string());
    }
    Some(
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
            .display()
            .to_string(),
    )
}

fn default_receipt_store_root(app_id: &str, receipt_level: &ReportLevelV1) -> Option<String> {
    if receipt_level == &ReportLevelV1::Minimal {
        return None;
    }
    Some(format!(
        "target/aidens-receipts/{}",
        receipt_store_segment(app_id)
    ))
}

fn receipt_store_segment(app_id: &str) -> String {
    let mut segment = String::new();
    let mut last_dash = false;
    for ch in app_id.trim().chars() {
        let next = if ch.is_ascii_alphanumeric() || ch == '_' {
            ch.to_ascii_lowercase()
        } else {
            '-'
        };
        if next == '-' {
            if !last_dash {
                segment.push(next);
            }
            last_dash = true;
        } else {
            segment.push(next);
            last_dash = false;
        }
    }
    let segment = segment.trim_matches('-').to_string();
    if segment.is_empty() {
        "aidens-cli".into()
    } else {
        segment
    }
}

fn plan_from_config(cfg: &AiDENsConfigV1) -> Result<AiDENsAppPlanV1> {
    let profile = profile_for_config(cfg)?;
    let mut input = ExecutionPlanAssemblyInputV1::from(profile.expand(cfg.app_id.clone())?);
    input.memory_mode = cfg.memory_mode.clone();
    input.receipt_level = cfg.receipt_level.clone();
    input.enabled_tool_bundles = cfg.tools.enabled_bundles.clone();
    Ok(assemble_execution_plan(input)
        .map_err(anyhow::Error::msg)?
        .plan)
}

fn compile_config_plan(config_status: &str, cfg: &AiDENsConfigV1) -> Result<AiDENsCompiledPlanV1> {
    let plan = plan_from_config(cfg)?;
    plan.validate().map_err(anyhow::Error::msg)?;
    validate_plan_runtime_contract(&plan, cfg)?;
    let provider_route = route_for_config(cfg);
    let tool_exposure = tool_exposure_for_config(cfg);
    let doctor = doctor_report_for_config(config_status, cfg);
    let config_apply_receipt = ConfigApplyReportV1::new(ConfigApplyReportDraftV1 {
        app_id: cfg.app_id.clone(),
        config_source: config_status.into(),
        provider_route: provider_route.clone(),
        tool_exposure: tool_exposure.clone(),
        memory_mode: plan.memory_mode.clone(),
        receipt_level: plan.receipt_level.clone(),
        enabled_tool_bundles: cfg.tools.enabled_bundles.clone(),
        sandbox_root: cfg.tools.sandbox_root.clone(),
        applied: true,
        reason_codes: vec!["plan-kit:execution-plan-assembly-only".into()],
    });
    let parity_report = plan_runtime_parity_report(&plan, &provider_route, &tool_exposure, &doctor);
    if !parity_report.is_passing() {
        bail!(
            "plan/runtime parity failed: {}",
            parity_report.mismatches.join("; ")
        );
    }
    Ok(AiDENsCompiledPlanV1 {
        plan_id: ArtifactId::new("compiled-plan"),
        plan,
        provider_route,
        tool_exposure,
        doctor,
        config_apply_receipt,
        parity_report,
    })
}

fn validate_plan_runtime_contract(plan: &AiDENsAppPlanV1, cfg: &AiDENsConfigV1) -> Result<()> {
    if plan.provider_required && is_disabled_provider(&cfg.provider.kind) {
        bail!("provider_required plan cannot treat disabled provider as valid")
    }
    let readiness = provider_readiness_for_spec(&provider_spec_from_config(&cfg.provider));
    if plan.provider_required && !readiness.executable {
        bail!(
            "provider_required plan has no executable provider: {}",
            readiness.reason_codes.join(",")
        )
    }
    ensure_memory_store_policy(cfg)?;
    Ok(())
}

fn profile_for_config(cfg: &AiDENsConfigV1) -> Result<AiDENsProfile> {
    match cfg.profile_id.as_deref() {
        Some(profile_id) => AiDENsProfile::from_id(profile_id)
            .ok_or_else(|| anyhow::anyhow!("unknown AiDENs profile: {profile_id}")),
        None => Ok(AiDENsProfile::ChatOnly),
    }
}

fn ensure_profile_policy(cfg: &AiDENsConfigV1) -> Result<()> {
    profile_for_config(cfg).map(|_| ())
}

fn ensure_memory_store_policy(cfg: &AiDENsConfigV1) -> Result<()> {
    if cfg.memory_mode == MemoryModeV1::Required && cfg.memory.store_root.is_none() {
        bail!(
            "memory-required-without-durable-store: memory_mode=required needs [memory].store_root"
        )
    }
    Ok(())
}

fn route_for_config(cfg: &AiDENsConfigV1) -> ProviderRouteReportV1 {
    let spec = provider_spec_from_config(&cfg.provider);
    route_receipt_for_spec(&spec)
}

fn is_disabled_provider(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "" | "disabled" | "none"
    )
}

fn provider_spec_from_config(provider: &ProviderConfigV1) -> ProviderSpecV1 {
    ProviderSpecV1 {
        kind: provider.kind.clone(),
        model: provider.model.clone(),
        api_key: provider.api_key.clone(),
        base_url: provider.base_url.clone(),
        mock_response: provider.mock_response.clone(),
        native_tool_probe: None,
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_permit_run_tests;
