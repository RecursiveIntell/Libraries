//! Safe app builder and profile expansion.

use aidens_config::load_config_file;
use aidens_contracts::{
    AiDENsAppPlanV1, ApiHonestyReportV1, ConfigApplyReportDraftV1, ConfigApplyReportV1,
    MemoryModeV1, ReportLevelV1,
};
use aidens_permit_kit::PermitPolicyV1;
use aidens_plan_kit::{assemble_execution_plan, ExecutionPlanAssemblyInputV1};
use aidens_provider_kit::{provider_readiness_for_spec, ProviderSpecV1};
use aidens_receipts::CanonicalEventLogConfig;
use aidens_runner::{AiDENsRunInput, AiDENsRunner};
use aidens_tool_kit::{
    registry_from_enabled_bundles, registry_from_enabled_bundles_with_web_provider,
    registry_from_enabled_bundles_with_web_provider_id, ToolExposurePolicyV1, ToolRegistryV1,
    WebSearchProvider,
};
use anyhow::bail;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiDENsProfile {
    ChatOnly,
    CodingAgent,
    MemoryAgent,
    AutonomousDaemon,
    ResearchWorkbench,
    DesktopAssistant,
}

impl AiDENsProfile {
    pub fn all() -> [Self; 6] {
        [
            Self::ChatOnly,
            Self::CodingAgent,
            Self::MemoryAgent,
            Self::AutonomousDaemon,
            Self::ResearchWorkbench,
            Self::DesktopAssistant,
        ]
    }

    pub fn from_id(profile_id: &str) -> Option<Self> {
        match profile_id.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat-only" => Some(Self::ChatOnly),
            "coding" | "coding-agent" => Some(Self::CodingAgent),
            "memory" | "memory-agent" => Some(Self::MemoryAgent),
            "daemon" | "autonomous-daemon" => Some(Self::AutonomousDaemon),
            "research" | "research-workbench" => Some(Self::ResearchWorkbench),
            "desktop" | "desktop-assistant" => Some(Self::DesktopAssistant),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::ChatOnly => "chat-only",
            Self::CodingAgent => "coding-agent",
            Self::MemoryAgent => aidens_profile_memory::PROFILE_ID,
            Self::AutonomousDaemon => aidens_profile_daemon::PROFILE_ID,
            Self::ResearchWorkbench => aidens_profile_research::PROFILE_ID,
            Self::DesktopAssistant => aidens_profile_desktop::PROFILE_ID,
        }
    }

    pub fn product_surface_status(self) -> &'static str {
        match self {
            Self::ChatOnly | Self::CodingAgent => "supported",
            Self::MemoryAgent => aidens_profile_memory::SUPPORT_TIER,
            Self::AutonomousDaemon => aidens_profile_daemon::SUPPORT_TIER,
            Self::ResearchWorkbench => aidens_profile_research::SUPPORT_TIER,
            Self::DesktopAssistant => aidens_profile_desktop::SUPPORT_TIER,
        }
    }

    pub fn product_surface_note(self) -> &'static str {
        match self {
            Self::ChatOnly => "supported chat profile with no tools by default",
            Self::CodingAgent => "supported coding profile; side-effect tools remain permit-gated",
            Self::MemoryAgent => {
                "memory starter plan; generic runs do not inject persistent memory"
            }
            Self::AutonomousDaemon => {
                "daemon starter plan; read-only tool defaults, no unattended worker"
            }
            Self::ResearchWorkbench => {
                "starter research profile; read-only local sources plus Keenable web search and fetch; queries leave the machine and each call needs a permit"
            }
            Self::DesktopAssistant => {
                "starter interactive profile; reads and proposes changes, applying needs a permit, the agent runner does not accept it yet"
            }
        }
    }

    pub fn runtime_defaults(
        self,
        app_id: impl Into<String>,
    ) -> anyhow::Result<AiDENsRuntimeDefaultsV1> {
        let app_id = app_id.into();
        let plan = self.expand(app_id.clone())?;
        let provider_route = match self {
            Self::CodingAgent => "explicit-mock-fixture",
            _ => "disabled",
        };
        Ok(AiDENsRuntimeDefaultsV1 {
            app_id,
            profile_id: self.id().into(),
            support_tier: self.product_surface_status().into(),
            provider_route: provider_route.into(),
            receipt_store_root: default_receipt_store_root(&plan.app_id, &plan.receipt_level),
            sandbox_root: ".".into(),
            receipt_level: plan.receipt_level,
            enabled_tool_bundles: plan.enabled_tool_bundles,
            disabled_tool_bundles: plan.disabled_tool_bundles,
            permit_policy: "side-effect-tools-require-explicit-scoped-permits".into(),
            hidden_defaults: false,
        })
    }

    pub fn expand(self, app_id: impl Into<String>) -> anyhow::Result<AiDENsAppPlanV1> {
        let app_id = app_id.into();
        let input: ExecutionPlanAssemblyInputV1 = match self {
            Self::ChatOnly => ExecutionPlanAssemblyInputV1 {
                app_id,
                profile_id: self.id().into(),
                provider_required: true,
                memory_mode: MemoryModeV1::Disabled,
                receipt_level: ReportLevelV1::Standard,
                dangerous_auto_approval: false,
                risk_disclosures: Vec::new(),
                enabled_tool_bundles: Vec::new(),
                disabled_tool_bundles: Vec::new(),
            },
            Self::CodingAgent => aidens_profile_coding::coding_agent_plan(app_id).into(),
            Self::MemoryAgent => aidens_profile_memory::memory_agent_plan(app_id).into(),
            Self::AutonomousDaemon => aidens_profile_daemon::autonomous_daemon_plan(app_id).into(),
            Self::ResearchWorkbench => {
                aidens_profile_research::research_workbench_plan(app_id).into()
            }
            Self::DesktopAssistant => aidens_profile_desktop::desktop_assistant_plan(app_id).into(),
        };
        Ok(assemble_execution_plan(input)
            .map_err(anyhow::Error::msg)?
            .plan)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiDENsRuntimeDefaultsV1 {
    pub app_id: String,
    pub profile_id: String,
    pub support_tier: String,
    pub provider_route: String,
    pub receipt_store_root: Option<String>,
    pub sandbox_root: String,
    pub receipt_level: ReportLevelV1,
    pub enabled_tool_bundles: Vec<String>,
    pub disabled_tool_bundles: Vec<String>,
    pub permit_policy: String,
    pub hidden_defaults: bool,
}

#[derive(Debug, Clone)]
pub struct AiDENsApp {
    runner: AiDENsRunner,
    plan: AiDENsAppPlanV1,
    config_apply_receipt: Option<ConfigApplyReportV1>,
    api_honesty_receipts: Vec<ApiHonestyReportV1>,
}

impl AiDENsApp {
    pub fn builder() -> AiDENsAppBuilder {
        AiDENsAppBuilder::default()
    }

    pub async fn run(&self) -> anyhow::Result<()> {
        let output = self.run_once("doctor-run").await?;
        println!("{}", output.text);
        Ok(())
    }

    pub async fn run_once(
        &self,
        prompt: impl Into<String>,
    ) -> anyhow::Result<aidens_runner::AiDENsRunOutput> {
        self.runner
            .run_with_tool_policy(AiDENsRunInput::new(prompt), self.tool_policy())
            .await
    }

    /// The runner's default tool policy, plus permit-gated network tools when
    /// this app's bundles turn them on (the research profile's `web-search`
    /// and `web-fetch`). Network tools still need a scoped permit to run.
    pub fn tool_policy(&self) -> ToolExposurePolicyV1 {
        ToolExposurePolicyV1::coding_agent_default()
            .allowing_network_tools_for_bundles(&self.plan.enabled_tool_bundles)
    }

    /// The per-turn wall-clock limit in force for this app, in milliseconds.
    pub fn max_turn_millis(&self) -> u64 {
        self.runner.max_turn_millis()
    }

    pub fn plan(&self) -> &AiDENsAppPlanV1 {
        &self.plan
    }

    pub fn provider_route(&self) -> aidens_contracts::ProviderRouteReportV1 {
        self.runner.provider_route()
    }

    pub fn tool_ids(&self) -> Vec<String> {
        self.runner.tool_ids()
    }

    pub fn list_tools(&self) -> Vec<String> {
        self.tool_ids()
    }

    pub fn executable_tool_ids(&self) -> Vec<String> {
        self.runner.executable_tool_ids()
    }

    pub fn inspect_tools(&self) -> aidens_contracts::ToolExposureSetV1 {
        self.runner.tool_exposure_with_policy(self.tool_policy())
    }

    pub fn config_apply_receipt(&self) -> Option<&ConfigApplyReportV1> {
        self.config_apply_receipt.as_ref()
    }

    pub fn api_honesty_receipts(&self) -> &[ApiHonestyReportV1] {
        &self.api_honesty_receipts
    }

    pub fn from_plan(plan: AiDENsAppPlanV1) -> AiDENsAppFromPlanBuilder {
        AiDENsAppFromPlanBuilder {
            plan,
            provider_spec: None,
            tools: None,
        }
    }

    pub fn from_config(config_file: impl Into<String>) -> AiDENsAppBuilder {
        Self::builder().config_file(config_file)
    }
}

#[derive(Debug, Clone)]
pub struct AiDENsAppBuilder {
    name: String,
    profile: AiDENsProfile,
    config_file: Option<String>,
    tools: Option<ToolRegistryV1>,
    native_tool_probe: Option<aidens_provider_kit::NativeToolProbeReceiptV1>,
    permit_policy: PermitPolicyV1,
    web_provider: Option<Arc<dyn WebSearchProvider>>,
    memory_mock_embedder: bool,
}

impl Default for AiDENsAppBuilder {
    fn default() -> Self {
        Self {
            name: "aidens-app".into(),
            profile: AiDENsProfile::ChatOnly,
            config_file: None,
            native_tool_probe: None,
            tools: None,
            permit_policy: PermitPolicyV1::default(),
            web_provider: None,
            memory_mock_embedder: false,
        }
    }
}

impl AiDENsAppBuilder {
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn profile(mut self, profile: AiDENsProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn config_file(mut self, config_file: impl Into<String>) -> Self {
        self.config_file = Some(config_file.into());
        self
    }

    /// Native tool-calling evidence for the configured Ollama model. Applied only
    /// when the receipt names the same model; config alone can never enable it.
    pub fn native_tool_probe(
        mut self,
        receipt: aidens_provider_kit::NativeToolProbeReceiptV1,
    ) -> Self {
        self.native_tool_probe = Some(receipt);
        self
    }

    pub fn tools(mut self, tools: ToolRegistryV1) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Permits the runner's dispatcher checks before any side-effect or
    /// network tool runs (D-G4). `aidens run --permit-json` sets this. The
    /// default is the empty policy, so a web tool stays blocked until a grant
    /// scoped to its provider endpoint is supplied.
    /// Use the deterministic hash embedder for run-path memory grounding
    /// instead of the local Ollama embedder. Exact-text matching only; every
    /// receipt labels it `mock-deterministic-not-semantic`. Tests and offline
    /// checks only.
    pub fn memory_mock_embedder_not_semantic(mut self) -> Self {
        self.memory_mock_embedder = true;
        self
    }

    pub fn permit_policy(mut self, permit_policy: PermitPolicyV1) -> Self {
        self.permit_policy = permit_policy;
        self
    }

    /// Use this web provider for `web-search` and `web-fetch` instead of the
    /// one named by config or environment. The provider still has to pass
    /// `validate_web_provider` and still needs a permit for its origin. This
    /// is the injection point for mock transports in tests.
    pub fn web_provider(mut self, provider: Arc<dyn WebSearchProvider>) -> Self {
        self.web_provider = Some(provider);
        self
    }

    pub async fn build(self) -> anyhow::Result<AiDENsApp> {
        let mut plan = self.profile.expand(&self.name)?;
        let mut runner = AiDENsRunner::builder();
        let mut tools = self.tools;
        let explicit_tools = tools.is_some();
        let mut sandbox_root = None;
        let mut config_source = None;
        let mut receipt_store_root = default_receipt_store_root(&plan.app_id, &plan.receipt_level);
        let mut memory_store_root = None;
        let mut turn_deadline_seconds = None;
        let mut api_honesty_receipts = Vec::new();
        let mut config_tool_bundles = Vec::new();
        if let Some(config_file) = self.config_file {
            let loaded = load_config_file(config_file)?;
            config_source = Some(format!("loaded {}", loaded.path.display()));
            let profile = config_profile_or_default(&loaded.config, self.profile)?;
            plan = profile.expand(loaded.config.app_id.clone())?;
            plan.memory_mode = loaded.config.memory_mode.clone();
            plan.receipt_level = loaded.config.receipt_level.clone();
            plan.enabled_tool_bundles = loaded.config.tools.enabled_bundles.clone();
            receipt_store_root = receipt_store_root_for_config(&loaded.config, &loaded.path);
            memory_store_root = memory_store_root_for_config(&loaded.config, &loaded.path);
            turn_deadline_seconds = loaded.config.budget.turn_deadline_seconds;
            config_tool_bundles = loaded.config.tools.enabled_bundles.clone();
            sandbox_root = loaded.config.tools.sandbox_root.clone();
            let mut provider_spec = provider_spec_from_config(&loaded.config.provider);
            if let Some(receipt) = self.native_tool_probe.as_ref() {
                if provider_spec.kind.trim().eq_ignore_ascii_case("ollama")
                    && provider_spec.model.as_deref() == Some(receipt.model.as_str())
                {
                    provider_spec.native_tool_probe = Some(receipt.clone());
                }
            }
            runner = runner
                .provider_spec(provider_spec)
                .receipt_level(loaded.config.receipt_level.clone());
            if explicit_tools {
                api_honesty_receipts.push(ApiHonestyReportV1::honored(
                    "AiDENsAppBuilder::tools",
                    vec!["custom-tool-registry".into()],
                    vec!["custom-tool-registry".into()],
                ));
            } else if let Some(provider) = self.web_provider.clone() {
                tools = Some(registry_from_enabled_bundles_with_web_provider(
                    &loaded.config.tools.enabled_bundles,
                    loaded.config.tools.sandbox_root.as_deref(),
                    provider,
                )?);
            } else {
                tools = Some(registry_from_enabled_bundles_with_web_provider_id(
                    &loaded.config.tools.enabled_bundles,
                    loaded.config.tools.sandbox_root.as_deref(),
                    loaded.config.tools.web_provider.as_deref(),
                ));
            }
        }
        plan.validate().map_err(anyhow::Error::msg)?;
        ensure_memory_store_policy(&plan, memory_store_root.as_deref())?;
        let final_tools = tools.unwrap_or_else(|| {
            if plan.enabled_tool_bundles.is_empty() {
                ToolRegistryV1::default()
            } else {
                registry_from_enabled_bundles(&plan.enabled_tool_bundles, Some("."))
            }
        });
        runner = runner
            .tools(final_tools.clone())
            .permit_policy(self.permit_policy.clone())
            .receipt_level(plan.receipt_level.clone());
        if let Some(seconds) = turn_deadline_seconds {
            runner = runner.max_turn_millis(seconds.saturating_mul(1_000));
        }
        // A configured durable root grounds every run unless memory is
        // disabled. The namespace is the app id, so two apps sharing one
        // root never read each other's facts.
        if plan.memory_mode != MemoryModeV1::Disabled {
            if let Some(root) = memory_store_root.as_deref() {
                let mut grounding = aidens_runner::RunMemoryGroundingV1::production(
                    root,
                    plan.app_id.clone(),
                    plan.memory_mode == MemoryModeV1::Required,
                );
                if self.memory_mock_embedder {
                    grounding = grounding.with_mock_embedder_not_semantic();
                }
                runner = runner.memory_grounding(grounding);
            }
        }
        if let Some(root) = receipt_store_root.clone() {
            runner = runner.canonical_receipt_log_config(CanonicalEventLogConfig::for_root(root));
        }
        let runner = runner.app_id(plan.app_id.clone()).build()?;
        let config_apply_receipt = config_source.map(|source| {
            let route = runner.provider_route();
            let policy = ToolExposurePolicyV1::read_only_default()
                .allowing_network_tools_for_bundles(&plan.enabled_tool_bundles)
                .for_provider_route(&route);
            let exposure = final_tools.plan_exposure(&policy);
            let mut reason_codes = Vec::new();
            if explicit_tools && !config_tool_bundles.is_empty() {
                reason_codes.push("builder-tools-override-config-tool-bundles".into());
            }
            if let Some(store) = runner.canonical_receipt_log_config() {
                reason_codes.push(format!(
                    "canonical-receipt-log:{}",
                    store.root_path.display()
                ));
            } else {
                reason_codes.push("receipt-store-not-configured".into());
            }
            if let Some(root) = memory_store_root.as_deref() {
                reason_codes.push(format!("durable-memory-store:{root}"));
            } else if plan.memory_mode == MemoryModeV1::Required {
                reason_codes.push("memory-required-without-durable-store".into());
            }
            ConfigApplyReportV1::new(ConfigApplyReportDraftV1 {
                app_id: plan.app_id.clone(),
                config_source: source,
                provider_route: route,
                tool_exposure: exposure,
                memory_mode: plan.memory_mode.clone(),
                receipt_level: plan.receipt_level.clone(),
                enabled_tool_bundles: config_tool_bundles,
                sandbox_root,
                applied: true,
                reason_codes,
            })
        });
        Ok(AiDENsApp {
            runner,
            plan,
            config_apply_receipt,
            api_honesty_receipts,
        })
    }
}

fn config_profile_or_default(
    cfg: &aidens_config::AiDENsConfigV1,
    default: AiDENsProfile,
) -> anyhow::Result<AiDENsProfile> {
    match cfg.profile_id.as_deref() {
        Some(profile_id) => AiDENsProfile::from_id(profile_id)
            .ok_or_else(|| anyhow::anyhow!("unknown AiDENs profile: {profile_id}")),
        None => Ok(default),
    }
}

fn provider_spec_from_config(provider: &aidens_config::ProviderConfigV1) -> ProviderSpecV1 {
    ProviderSpecV1 {
        kind: provider.kind.clone(),
        model: provider.model.clone(),
        api_key: provider.api_key.clone(),
        base_url: provider.base_url.clone(),
        mock_response: provider.mock_response.clone(),
        native_tool_probe: None,
    }
}

#[derive(Debug, Clone)]
pub struct AiDENsAppFromPlanBuilder {
    plan: AiDENsAppPlanV1,
    provider_spec: Option<ProviderSpecV1>,
    tools: Option<ToolRegistryV1>,
}

impl AiDENsAppFromPlanBuilder {
    pub fn provider_spec(mut self, provider_spec: ProviderSpecV1) -> Self {
        self.provider_spec = Some(provider_spec);
        self
    }

    pub fn mock_provider(mut self, response: impl Into<String>) -> Self {
        self.provider_spec = Some(ProviderSpecV1 {
            kind: "mock".into(),
            mock_response: Some(response.into()),
            ..ProviderSpecV1::default()
        });
        self
    }

    pub fn tools(mut self, tools: ToolRegistryV1) -> Self {
        self.tools = Some(tools);
        self
    }

    pub async fn build(self) -> anyhow::Result<AiDENsApp> {
        self.plan.validate().map_err(anyhow::Error::msg)?;
        ensure_memory_store_policy(&self.plan, None)?;
        let provider_spec = match self.provider_spec {
            Some(provider_spec) => provider_spec,
            None if self.plan.provider_required => {
                bail!(
                    "provider-unbound: AiDENsApp::from_plan requires provider_spec for provider_required plans"
                )
            }
            None => ProviderSpecV1::new("disabled"),
        };
        let readiness = provider_readiness_for_spec(&provider_spec);
        if self.plan.provider_required && !readiness.configured {
            bail!("provider-unbound: provider_required plan cannot use disabled provider")
        }
        if self.plan.provider_required && !readiness.executable {
            bail!(
                "provider-blocked: provider_required plan cannot build executable runtime: {}",
                readiness.reason_codes.join(",")
            )
        }
        let tools = self.tools.unwrap_or_else(|| {
            if self.plan.enabled_tool_bundles.is_empty() {
                ToolRegistryV1::default()
            } else {
                registry_from_enabled_bundles(&self.plan.enabled_tool_bundles, Some("."))
            }
        });
        let runner = AiDENsRunner::builder()
            .app_id(self.plan.app_id.clone())
            .provider_spec(provider_spec)
            .tools(tools)
            .receipt_level(self.plan.receipt_level.clone());
        let runner = if let Some(root) =
            default_receipt_store_root(&self.plan.app_id, &self.plan.receipt_level)
        {
            runner.canonical_receipt_log_config(CanonicalEventLogConfig::for_root(root))
        } else {
            runner
        };
        let runner = runner.build()?;
        Ok(AiDENsApp {
            runner,
            plan: self.plan,
            config_apply_receipt: None,
            api_honesty_receipts: vec![ApiHonestyReportV1::honored(
                "AiDENsApp::from_plan",
                vec![
                    "plan".into(),
                    "provider_spec".into(),
                    "tool_registry".into(),
                ],
                vec![
                    "plan".into(),
                    "provider_spec".into(),
                    "tool_registry".into(),
                ],
            )],
        })
    }
}

fn receipt_store_root_for_config(
    cfg: &aidens_config::AiDENsConfigV1,
    config_path: &Path,
) -> Option<String> {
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

/// Where an app's durable memory lives and which namespace it reads and
/// writes, as selected by its config file. `aidens memory add --config` and
/// the run path both use this, so a fact stored for an app is the fact its
/// runs see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMemoryTargetV1 {
    pub store_root: PathBuf,
    pub namespace: String,
}

pub fn memory_target_for_config(config_file: &str) -> anyhow::Result<AppMemoryTargetV1> {
    let loaded = load_config_file(config_file)?;
    let Some(root) = memory_store_root_for_config(&loaded.config, &loaded.path) else {
        bail!("memory-store-root-not-configured: {config_file} has no [memory].store_root")
    };
    Ok(AppMemoryTargetV1 {
        store_root: PathBuf::from(root),
        namespace: loaded.config.app_id.clone(),
    })
}

fn memory_store_root_for_config(
    cfg: &aidens_config::AiDENsConfigV1,
    config_path: &Path,
) -> Option<String> {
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

fn ensure_memory_store_policy(
    plan: &AiDENsAppPlanV1,
    memory_store_root: Option<&str>,
) -> anyhow::Result<()> {
    if plan.memory_mode == MemoryModeV1::Required && memory_store_root.is_none() {
        bail!(
            "memory-required-without-durable-store: memory_mode=required needs [memory].store_root"
        )
    }
    Ok(())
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
        "aidens-app".into()
    } else {
        segment
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidens_contracts::CanonicalToolSideEffectClass;

    #[test]
    fn coding_profile_expands_to_visible_plan_without_dangerous_auto_grants() {
        let plan = AiDENsProfile::CodingAgent.expand("agent").unwrap();

        assert!(!plan.dangerous_auto_approval);
        assert!(!plan.risk_disclosures.is_empty());
        assert!(plan
            .risk_disclosures
            .iter()
            .all(|risk| !risk.granted_by_default && risk.permit_required));
        assert!(plan
            .disabled_tool_bundles
            .contains(&"dangerous-auto-approval".into()));
        assert!(plan.risk_summary().contains("permit_required=true"));
    }

    #[test]
    fn p28_profile_expansion_is_result_bearing_not_panic_based() {
        let plan = AiDENsProfile::CodingAgent
            .expand("p28-result-bearing-agent")
            .expect("valid built-in profile expands");
        assert_eq!(plan.profile_id, "coding-agent");
        assert!(plan.validate().is_ok());
    }

    #[test]
    fn product_profile_catalog_marks_partial_surfaces() {
        let catalog = AiDENsProfile::all()
            .into_iter()
            .map(|profile| (profile.id(), profile.product_surface_status()))
            .collect::<Vec<_>>();

        assert!(catalog.contains(&("chat-only", "supported")));
        assert!(catalog.contains(&("coding-agent", "supported")));
        assert!(catalog.contains(&("memory-agent", "starter-local")));
        assert!(catalog.contains(&("autonomous-daemon", "starter-local")));
        assert!(catalog.contains(&("research-workbench", "starter-local")));
        assert!(catalog.contains(&("desktop-assistant", "starter-local")));
    }

    #[test]
    fn every_profile_expands_and_round_trips_its_id() {
        for profile in AiDENsProfile::all() {
            let plan = profile.expand("agent").unwrap();
            assert_eq!(plan.profile_id, profile.id());
            assert_eq!(AiDENsProfile::from_id(profile.id()), Some(profile));
            assert!(plan.validate().is_ok());
            assert!(plan
                .risk_disclosures
                .iter()
                .all(|risk| !risk.granted_by_default && risk.permit_required));
        }
    }

    #[test]
    fn starter_profiles_enable_only_read_only_tools_the_runtime_exposes() {
        let local = ToolRegistryV1::safe_coding_with_dispatchers(std::env::temp_dir()).unwrap();
        let web_declarations = aidens_tool_kit::web_tool_declarations(
            &aidens_tool_kit::WEB_TOOL_BUNDLES
                .iter()
                .map(|bundle| (*bundle).to_string())
                .collect::<Vec<_>>(),
        );
        for profile in [
            AiDENsProfile::MemoryAgent,
            AiDENsProfile::AutonomousDaemon,
            AiDENsProfile::ResearchWorkbench,
            AiDENsProfile::DesktopAssistant,
        ] {
            let plan = profile.expand("agent").unwrap();
            assert!(!plan.enabled_tool_bundles.is_empty(), "{}", profile.id());
            for bundle in &plan.enabled_tool_bundles {
                let tool_id = format!("aidens:{bundle}:1");
                if let Some(descriptor) = local.descriptor(&tool_id) {
                    assert!(
                        descriptor.read_only
                            && descriptor.risk_class == CanonicalToolSideEffectClass::ReadOnly,
                        "{} enables non-read-only bundle {bundle}",
                        profile.id()
                    );
                    continue;
                }
                let descriptor = web_declarations
                    .iter()
                    .find(|descriptor| descriptor.tool_id() == tool_id)
                    .unwrap_or_else(|| panic!("{} enables unknown bundle {bundle}", profile.id()));
                assert_eq!(
                    profile,
                    AiDENsProfile::ResearchWorkbench,
                    "only the research profile may enable network bundle {bundle}"
                );
                assert_eq!(
                    descriptor.risk_class,
                    CanonicalToolSideEffectClass::Analysis
                );
            }
        }
    }

    #[test]
    fn only_the_research_profile_turns_on_network_tools() {
        assert_eq!(
            aidens_profile_research::NETWORK_TOOL_BUNDLES,
            aidens_tool_kit::WEB_TOOL_BUNDLES
        );
        for profile in AiDENsProfile::all() {
            let plan = profile.expand("agent").unwrap();
            let network_on = aidens_tool_kit::web_tool_bundles_enabled(&plan.enabled_tool_bundles);
            assert_eq!(
                network_on,
                profile == AiDENsProfile::ResearchWorkbench,
                "{}",
                profile.id()
            );
            assert!(!plan.enabled_tool_bundles.contains(&"network-auto".into()));
            let registry =
                aidens_tool_kit::registry_from_enabled_bundles(&plan.enabled_tool_bundles, None);
            for tool_id in [
                aidens_tool_kit::WEB_SEARCH_TOOL_ID,
                aidens_tool_kit::WEB_FETCH_TOOL_ID,
                "aidens:network:1",
            ] {
                let expected = network_on && tool_id != "aidens:network:1";
                assert_eq!(
                    registry.contains_tool_id(tool_id),
                    expected,
                    "{} {tool_id}",
                    profile.id()
                );
            }
        }
    }

    #[tokio::test]
    async fn research_app_offers_web_tools_only_behind_a_permit() {
        let app = AiDENsApp::from_plan(AiDENsProfile::ResearchWorkbench.expand("agent").unwrap())
            .mock_provider("ok")
            .build()
            .await
            .unwrap();
        let exposure = app.inspect_tools();
        for tool_id in [
            aidens_tool_kit::WEB_SEARCH_TOOL_ID,
            aidens_tool_kit::WEB_FETCH_TOOL_ID,
        ] {
            assert!(app.tool_ids().contains(&tool_id.to_string()));
            assert!(!exposure.exposed_tool_ids.contains(&tool_id.to_string()));
            assert!(exposure.blocked_tool_ids.contains(&tool_id.to_string()));
        }
        assert!(exposure
            .reason_codes
            .contains(&"permit-required:analysis".into()));
        let web_requests = exposure
            .approval_requests
            .iter()
            .filter(|request| request.tool_id.starts_with("aidens:web-"))
            .collect::<Vec<_>>();
        assert_eq!(web_requests.len(), 2);
        assert!(web_requests
            .iter()
            .all(|request| request.sandbox_root == aidens_tool_kit::KEENABLE_DEFAULT_BASE_URL));

        let coding = AiDENsApp::from_plan(AiDENsProfile::CodingAgent.expand("agent").unwrap())
            .mock_provider("ok")
            .build()
            .await
            .unwrap();
        assert!(!coding
            .tool_policy()
            .allowed_risk_classes
            .contains(&CanonicalToolSideEffectClass::Analysis));
    }

    #[test]
    fn starter_profiles_set_memory_modes_that_fit_their_purpose() {
        let mode = |profile: AiDENsProfile| profile.expand("agent").unwrap().memory_mode;
        assert_eq!(mode(AiDENsProfile::MemoryAgent), MemoryModeV1::Required);
        assert_eq!(
            mode(AiDENsProfile::AutonomousDaemon),
            MemoryModeV1::Disabled
        );
        assert_eq!(
            mode(AiDENsProfile::ResearchWorkbench),
            MemoryModeV1::Optional
        );
        assert_eq!(
            mode(AiDENsProfile::DesktopAssistant),
            MemoryModeV1::Optional
        );
    }

    #[test]
    fn runtime_defaults_are_visible_receipt_first_and_permit_gated() {
        let defaults = AiDENsProfile::CodingAgent
            .runtime_defaults("generated-agent")
            .unwrap();

        assert_eq!(defaults.profile_id, "coding-agent");
        assert_eq!(defaults.provider_route, "explicit-mock-fixture");
        assert_eq!(defaults.receipt_level, ReportLevelV1::Full);
        assert_eq!(
            defaults.receipt_store_root.as_deref(),
            Some("target/aidens-receipts/generated-agent")
        );
        assert_eq!(defaults.sandbox_root, ".");
        assert!(!defaults.hidden_defaults);
        assert!(defaults
            .disabled_tool_bundles
            .contains(&"dangerous-auto-approval".into()));
        assert!(defaults.permit_policy.contains("explicit"));
    }

    #[tokio::test]
    async fn builder_loads_provider_from_config_file() {
        let dir = std::env::temp_dir().join(format!("aidens-app-kit-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            r#"
app_id = "configured-agent"
memory_mode = "optional"
receipt_level = "full"

[provider]
kind = "mock"
model = "mock-model"
mock_response = "configured response"

[receipts]
store_root = "receipts"
"#,
        )
        .unwrap();

        let app = AiDENsApp::builder()
            .name("ignored")
            .profile(AiDENsProfile::CodingAgent)
            .config_file(path.display().to_string())
            .build()
            .await
            .unwrap();

        assert_eq!(app.plan().app_id, "configured-agent");
        let output = app.run_once("hello").await.unwrap();
        assert_eq!(output.text, "configured response");
        assert_eq!(output.receipt.provider_route.unwrap().route_label, "mock");
        assert!(!output.durable_receipt_records.is_empty());
        assert!(dir
            .join("receipts")
            .join("canonical-receipts.ndjson")
            .exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn builder_rejects_unknown_profile_without_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "aidens-app-kit-profile-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            r#"
app_id = "configured-agent"
profile_id = "mystery-agent"
memory_mode = "disabled"
receipt_level = "standard"

[provider]
kind = "mock"
mock_response = "configured response"
"#,
        )
        .unwrap();

        let error = AiDENsApp::builder()
            .config_file(path.display().to_string())
            .build()
            .await
            .unwrap_err();

        assert!(error.to_string().contains("unknown AiDENs profile"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn from_plan_requires_explicit_provider_for_provider_required_plan() {
        let plan = AiDENsProfile::CodingAgent
            .expand("from-plan-agent")
            .unwrap();

        let error = AiDENsApp::from_plan(plan).build().await.unwrap_err();

        assert!(error.to_string().contains("provider-unbound"));
    }

    #[tokio::test]
    async fn from_plan_rejects_disabled_provider_for_provider_required_plan() {
        let plan = AiDENsProfile::CodingAgent
            .expand("from-plan-agent")
            .unwrap();

        let error = AiDENsApp::from_plan(plan)
            .provider_spec(ProviderSpecV1::new("disabled"))
            .build()
            .await
            .unwrap_err();

        assert!(error.to_string().contains("provider-unbound"));
        assert!(error.to_string().contains("disabled provider"));
    }

    #[tokio::test]
    async fn from_plan_honors_bound_provider_and_plan_tools() {
        let plan = AiDENsProfile::CodingAgent
            .expand("from-plan-agent")
            .unwrap();
        let receipt_root = Path::new("target")
            .join("aidens-receipts")
            .join("from-plan-agent");
        let _ = std::fs::remove_dir_all(&receipt_root);

        let app = AiDENsApp::from_plan(plan)
            .mock_provider("plan response")
            .build()
            .await
            .unwrap();

        assert_eq!(app.provider_route().route_label, "mock");
        assert!(app.tool_ids().contains(&"aidens:repo-read:1".into()));
        assert!(app
            .api_honesty_receipts()
            .iter()
            .all(ApiHonestyReportV1::all_inputs_honored));
        let output = app.run_once("hello").await.unwrap();
        assert_eq!(output.text, "plan response");
        let _ = std::fs::remove_dir_all(&receipt_root);
    }

    #[tokio::test]
    async fn explicit_builder_tool_registry_is_preserved_over_config_bundles() {
        let dir =
            std::env::temp_dir().join(format!("aidens-app-kit-tools-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            r#"
app_id = "configured-agent"
profile_id = "coding-agent"
memory_mode = "optional"
receipt_level = "full"

[provider]
kind = "mock"
model = "mock-model"
mock_response = "configured response"

[tools]
sandbox_root = "."
enabled_bundles = ["safe-coding"]

[receipts]
store_root = "receipts"
"#,
        )
        .unwrap();

        let app = AiDENsApp::builder()
            .config_file(path.display().to_string())
            .tools(ToolRegistryV1::default())
            .build()
            .await
            .unwrap();

        assert!(app.tool_ids().is_empty());
        assert!(app.list_tools().is_empty());
        assert!(app.inspect_tools().exposed_tool_ids.is_empty());
        let receipt = app.config_apply_receipt().expect("config apply receipt");
        assert!(receipt
            .reason_codes
            .contains(&"builder-tools-override-config-tool-bundles".into()));
        assert!(app
            .api_honesty_receipts()
            .iter()
            .any(ApiHonestyReportV1::all_inputs_honored));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_budget_config(name: &str, budget_block: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!(
            "aidens-app-kit-budget-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            format!(
                r#"
app_id = "budget-agent"
profile_id = "chat-only"
memory_mode = "disabled"
receipt_level = "standard"

[provider]
kind = "mock"
model = "mock-model"
mock_response = "ok"
{budget_block}
"#
            ),
        )
        .unwrap();
        (dir, path.display().to_string())
    }

    #[tokio::test]
    async fn config_turn_deadline_reaches_the_runner() {
        let (dir, path) = write_budget_config("set", "\n[budget]\nturn_deadline_seconds = 180\n");
        let app = AiDENsApp::from_config(path).build().await.unwrap();
        assert_eq!(app.max_turn_millis(), 180_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn absent_turn_deadline_keeps_the_runner_default() {
        let (dir, path) = write_budget_config("default", "");
        let app = AiDENsApp::from_config(path).build().await.unwrap();
        assert_eq!(app.max_turn_millis(), 30_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn out_of_range_turn_deadline_fails_the_build() {
        let (dir, path) = write_budget_config("zero", "\n[budget]\nturn_deadline_seconds = 0\n");
        let err = AiDENsApp::from_config(path).build().await.unwrap_err();
        assert!(
            format!("{err:#}").contains("budget.turn_deadline_seconds"),
            "{err:#}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_memory_config(name: &str, memory_mode: &str, store_root: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!(
            "aidens-app-kit-memory-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("aidens.toml");
        std::fs::write(
            &path,
            format!(
                r#"
app_id = "memory-app"
profile_id = "chat-only"
memory_mode = "{memory_mode}"
receipt_level = "standard"

[provider]
kind = "mock"
model = "mock-model"
mock_response = "ok"

[receipts]
store_root = "receipts"

[memory]
store_root = "{store_root}"
"#
            ),
        )
        .unwrap();
        (dir, path.display().to_string())
    }

    #[test]
    fn memory_target_for_config_resolves_root_and_app_namespace() {
        let (dir, path) = write_memory_config("target", "optional", "mem");
        let target = memory_target_for_config(&path).unwrap();
        assert_eq!(target.store_root, dir.join("mem"));
        assert_eq!(target.namespace, "memory-app");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn config_memory_root_grounds_the_run_and_receipts_the_injection() {
        let (dir, path) = write_memory_config("ground", "optional", "mem");
        let target = memory_target_for_config(&path).unwrap();
        let app = AiDENsApp::from_config(path)
            .memory_mock_embedder_not_semantic()
            .build()
            .await
            .unwrap();
        // Nothing stored yet: grounding ran and says it injected nothing.
        let output = app.run_once("anything").await.unwrap();
        assert!(
            output.receipt.warnings.contains(&format!(
                "memory-grounding:durable-namespace:{}",
                target.namespace
            )),
            "{:?}",
            output.receipt.warnings
        );
        assert!(output
            .receipt
            .warnings
            .contains(&"memory-grounding:durable-injected:none".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disabled_memory_mode_never_grounds_even_with_a_root() {
        let (dir, path) = write_memory_config("disabled", "disabled", "mem");
        let app = AiDENsApp::from_config(path)
            .memory_mock_embedder_not_semantic()
            .build()
            .await
            .unwrap();
        let output = app.run_once("anything").await.unwrap();
        assert!(!output
            .receipt
            .warnings
            .iter()
            .any(|warning| warning.starts_with("memory-grounding:")));
        assert!(
            !dir.join("mem").exists(),
            "disabled memory must not create a store"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
