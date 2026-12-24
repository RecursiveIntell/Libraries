//! Tool registry, exposure planning, and safe read-only dispatch.

use aidens_contracts::{
    generated_artifact_id_from_material, ApprovalRequestV1, ArtifactId, CanonicalBackpointerV1,
    CanonicalToolSideEffectClass, CapabilityGateDecisionDraftV1, CapabilityGateDecisionV1,
    CapabilityGateOutcomeV1, CommandRunReportV1, DisplayDigestV1, PatchApplyReportV1,
    PatchProposalV1, PermitUseReportV1, RepoListEntryV1, RepoListReportV1, RepoReadReportV1,
    SchemaValidationReportV1, ToolDescriptorV1, ToolExposureSetV1, ToolInvocationReportV1,
    ToolLifecycleStateV1, ToolProviderSchemaV1, ToolSchemaV1,
};
use aidens_permit_kit::{requires_permit, PermitCheckContextV1, PermitDecisionV1, PermitPolicyV1};
use aidens_security_kit::{validate_sandbox_path, PathSafetyError};
use anyhow::{anyhow, bail, Context};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod canonical_stack;
mod descriptors;
mod executors;
mod exposure;
mod patch_verify;
mod web;
mod web_provider;

pub use descriptors::*;
use executors::*;
pub use patch_verify::PatchVerifier;
pub use web::*;
pub use web_provider::*;

// Delegate tool-runtime types to the canonical llm_tool_runtime crate.
pub use llm_tool_runtime;

pub use exposure::ToolExposurePolicyV1;

#[derive(Debug, Clone, Default)]
pub struct ToolRegistryV1 {
    tools: BTreeMap<String, ToolDescriptorV1>,
    executors: BTreeMap<String, ToolExecutorV1>,
    sandbox_root: Option<PathBuf>,
    construction_degradation_reasons: Vec<String>,
}

#[derive(Debug, Clone)]
enum ToolExecutorV1 {
    RepoRead {
        sandbox_root: PathBuf,
    },
    RepoList {
        sandbox_root: PathBuf,
    },
    FileStat {
        sandbox_root: PathBuf,
    },
    RepoSearch {
        sandbox_root: PathBuf,
    },
    PatchPropose {
        sandbox_root: PathBuf,
    },
    PatchApply {
        sandbox_root: PathBuf,
    },
    RunChecks {
        sandbox_root: PathBuf,
    },
    PatchVerify {
        sandbox_root: PathBuf,
        verifier: PatchVerifier,
    },
    WebSearch {
        provider: Arc<dyn WebSearchProvider>,
    },
    WebFetch {
        provider: Arc<dyn WebSearchProvider>,
    },
}

impl ToolExecutorV1 {
    /// Permit scope for a network executor: the endpoint origin data goes to.
    fn network_permit_scope(&self) -> Option<String> {
        match self {
            Self::WebSearch { provider } | Self::WebFetch { provider } => {
                Some(provider.permit_scope())
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct GateDescriptorOutcome {
    outcome: CapabilityGateOutcomeV1,
    reason_codes: Vec<String>,
    approval_request: Option<ApprovalRequestV1>,
    permit_grant_id: Option<ArtifactId>,
    permit_use_receipt: Option<PermitUseReportV1>,
}

impl GateDescriptorOutcome {
    fn exposed() -> Self {
        Self {
            outcome: CapabilityGateOutcomeV1::Exposed,
            reason_codes: Vec::new(),
            approval_request: None,
            permit_grant_id: None,
            permit_use_receipt: None,
        }
    }

    fn exposed_with_permit(
        permit_use_receipt: PermitUseReportV1,
        permit_grant_id: ArtifactId,
    ) -> Self {
        Self {
            outcome: CapabilityGateOutcomeV1::Exposed,
            reason_codes: vec!["permit-scope-matched".into()],
            approval_request: None,
            permit_grant_id: Some(permit_grant_id),
            permit_use_receipt: Some(permit_use_receipt),
        }
    }

    fn hidden(reason_codes: Vec<String>) -> Self {
        Self {
            outcome: CapabilityGateOutcomeV1::Hidden,
            reason_codes,
            approval_request: None,
            permit_grant_id: None,
            permit_use_receipt: None,
        }
    }

    fn blocked(reason_codes: Vec<String>) -> Self {
        Self {
            outcome: CapabilityGateOutcomeV1::Blocked,
            reason_codes,
            approval_request: None,
            permit_grant_id: None,
            permit_use_receipt: None,
        }
    }

    fn blocked_with_approval(
        reason_codes: Vec<String>,
        approval_request: ApprovalRequestV1,
    ) -> Self {
        Self {
            outcome: CapabilityGateOutcomeV1::Blocked,
            reason_codes,
            approval_request: Some(approval_request),
            permit_grant_id: None,
            permit_use_receipt: None,
        }
    }
}

fn canonical_descriptor_from_aidens(
    descriptor: &ToolDescriptorV1,
) -> canonical_stack::CanonicalToolDescriptor {
    canonical_stack::CanonicalToolDescriptor {
        name: descriptor.tool_id(),
        version: descriptor.version.clone(),
        description: Some(descriptor.description.clone()),
        backend_kind: canonical_stack::ToolBackendKind::LocalFunction,
        input_schema: descriptor.schema.input_schema.clone(),
        output_mode: canonical_stack::ToolOutputMode::StructuredJson,
        read_only: descriptor.read_only,
        side_effect_class: descriptor.risk_class.clone(),
        idempotency_class: if descriptor.read_only {
            canonical_stack::ToolIdempotencyClass::Idempotent
        } else {
            canonical_stack::ToolIdempotencyClass::BestEffort
        },
        approval_kind: if requires_permit(&descriptor.risk_class) {
            canonical_stack::ToolApprovalKind::PolicyRequired
        } else {
            canonical_stack::ToolApprovalKind::None
        },
        timeout_ms: 30_000,
        concurrency_key: None,
        cache_ttl_ms: None,
        exposure_mode: if descriptor.hidden {
            canonical_stack::ToolExposureMode::Hidden
        } else {
            canonical_stack::ToolExposureMode::Auto
        },
        mcp_surface_kind: canonical_stack::McpSurfaceKind::Tool,
        exposure_policy: Default::default(),
        receipt_persistence: if descriptor.read_only || requires_permit(&descriptor.risk_class) {
            canonical_stack::ToolReceiptPersistence::ForgeRaw
        } else {
            canonical_stack::ToolReceiptPersistence::Ephemeral
        },
        output_size_limit_bytes: None,
        rollback_contract: None,
        effect_target: Default::default(),
        provider_payload: Some(serde_json::json!({
            "aidens_namespace": descriptor.namespace,
            "aidens_name": descriptor.name,
            "canonical_owner": "llm-tool-runtime",
        })),
    }
}

fn validate_tool_input_with_canonical_runtime(
    descriptor: &ToolDescriptorV1,
    input: &Value,
) -> SchemaValidationReportV1 {
    let canonical_descriptor = canonical_descriptor_from_aidens(descriptor);
    let errors = canonical_stack::validate_canonical_arguments(&canonical_descriptor, input)
        .err()
        .map(|error| vec![error.message])
        .unwrap_or_default();
    SchemaValidationReportV1::new(Some(&descriptor.schema.input_schema), input, errors)
        .with_tool_id(descriptor.tool_id())
}

impl ToolRegistryV1 {
    pub fn register_enabled(&mut self, descriptor: ToolDescriptorV1, enabled: bool) -> bool {
        if enabled {
            self.tools.insert(descriptor.tool_id(), descriptor);
            true
        } else {
            false
        }
    }

    pub fn register_enabled_with_repo_read_dispatcher(
        &mut self,
        descriptor: ToolDescriptorV1,
        enabled: bool,
        sandbox_root: impl AsRef<Path>,
    ) -> anyhow::Result<bool> {
        let tool_id = descriptor.tool_id();
        if !self.register_enabled(descriptor, enabled) {
            return Ok(false);
        }
        let sandbox_root = canonical_sandbox_root(sandbox_root.as_ref())?;
        self.sandbox_root = Some(sandbox_root.clone());
        self.executors
            .insert(tool_id, ToolExecutorV1::RepoRead { sandbox_root });
        Ok(true)
    }

    fn register_enabled_with_executor(
        &mut self,
        descriptor: ToolDescriptorV1,
        enabled: bool,
        sandbox_root: impl AsRef<Path>,
        executor: fn(PathBuf) -> ToolExecutorV1,
    ) -> anyhow::Result<bool> {
        let tool_id = descriptor.tool_id();
        if !self.register_enabled(descriptor, enabled) {
            return Ok(false);
        }
        let sandbox_root = canonical_sandbox_root(sandbox_root.as_ref())?;
        self.sandbox_root = Some(sandbox_root.clone());
        self.executors.insert(tool_id, executor(sandbox_root));
        Ok(true)
    }

    /// Register `aidens:patch-verify:1` explicitly. It is deliberately not part
    /// of the safe-coding plan: it executes model-authored checks, so a caller
    /// must choose a [`PatchVerifier`] configuration and the descriptor stays
    /// admin-class (permit-gated). The default verifier refuses to execute.
    pub fn register_patch_verify(
        &mut self,
        sandbox_root: impl AsRef<Path>,
        verifier: PatchVerifier,
    ) -> anyhow::Result<bool> {
        let descriptor = patch_verify_descriptor();
        let tool_id = descriptor.tool_id();
        if !self.register_enabled(descriptor, true) {
            return Ok(false);
        }
        let sandbox_root = canonical_sandbox_root(sandbox_root.as_ref())?;
        self.sandbox_root = Some(sandbox_root.clone());
        self.executors.insert(
            tool_id,
            ToolExecutorV1::PatchVerify {
                sandbox_root,
                verifier,
            },
        );
        Ok(true)
    }

    /// Register the web tools that `enabled_bundles` turns on (`web-search`,
    /// `web-fetch`) over `provider`. They are network tools: exposing or
    /// running them needs a permit scoped to the provider's origin. The
    /// provider is checked first ([`validate_web_provider`]); nothing is
    /// registered when it fails.
    pub fn register_web_tools(
        &mut self,
        provider: Arc<dyn WebSearchProvider>,
        enabled_bundles: &[String],
    ) -> Result<Vec<String>, WebProviderSelectionError> {
        validate_web_provider(provider.as_ref())?;
        let mut registered = Vec::new();
        for descriptor in web_tool_declarations(enabled_bundles) {
            let tool_id = descriptor.tool_id();
            let executor = if tool_id == WEB_SEARCH_TOOL_ID {
                ToolExecutorV1::WebSearch {
                    provider: Arc::clone(&provider),
                }
            } else {
                ToolExecutorV1::WebFetch {
                    provider: Arc::clone(&provider),
                }
            };
            if self.register_enabled(descriptor, true) {
                self.executors.insert(tool_id.clone(), executor);
                registered.push(tool_id);
            }
        }
        Ok(registered)
    }

    /// The web provider the registered web tools use, if any.
    pub fn web_provider_id(&self) -> Option<&str> {
        self.executors.values().find_map(|executor| match executor {
            ToolExecutorV1::WebSearch { provider } | ToolExecutorV1::WebFetch { provider } => {
                Some(provider.provider_id())
            }
            _ => None,
        })
    }

    /// Permit scope for one tool: the endpoint origin for network tools,
    /// otherwise the given sandbox scope.
    fn permit_scope_for(&self, tool_id: &str, sandbox_scope: Option<&str>) -> Option<String> {
        self.executors
            .get(tool_id)
            .and_then(ToolExecutorV1::network_permit_scope)
            .or_else(|| sandbox_scope.map(str::to_string))
    }

    pub fn with_sandbox_root(mut self, sandbox_root: impl AsRef<Path>) -> anyhow::Result<Self> {
        self.sandbox_root = Some(canonical_sandbox_root(sandbox_root.as_ref())?);
        Ok(self)
    }

    pub fn sandbox_root(&self) -> Option<&Path> {
        self.sandbox_root.as_deref()
    }

    pub fn contains_tool_id(&self, tool_id: &str) -> bool {
        self.tools.contains_key(tool_id)
    }

    pub fn descriptor(&self, tool_id: &str) -> Option<&ToolDescriptorV1> {
        self.tools.get(tool_id)
    }

    pub fn descriptors(&self) -> Vec<ToolDescriptorV1> {
        self.tools.values().cloned().collect()
    }

    pub fn tool_ids(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn executable_tool_ids(&self) -> Vec<String> {
        self.tools
            .keys()
            .filter(|tool_id| self.can_execute(tool_id))
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn expose_read_only(&self) -> ToolExposureSetV1 {
        self.plan_exposure(&ToolExposurePolicyV1::read_only_default())
    }

    pub fn can_execute(&self, tool_id: &str) -> bool {
        self.executors.contains_key(tool_id)
    }

    pub fn plan_exposure(&self, policy: &ToolExposurePolicyV1) -> ToolExposureSetV1 {
        self.plan_exposure_with_declarations(policy, self.descriptors())
    }

    pub fn plan_exposure_with_declarations(
        &self,
        policy: &ToolExposurePolicyV1,
        declarations: Vec<ToolDescriptorV1>,
    ) -> ToolExposureSetV1 {
        let mut declarations = declarations;
        declarations.sort_by_key(ToolDescriptorV1::tool_id);
        let mut exposed = Vec::new();
        let mut hidden = Vec::new();
        let mut blocked = Vec::new();
        let mut decisions = Vec::new();
        let mut approval_requests = Vec::new();
        let mut permit_use_receipts = Vec::new();
        let mut provider_tool_schemas = Vec::new();
        let mut reason_codes = self.construction_degradation_reasons.clone();
        let declared_tool_ids = declarations
            .iter()
            .map(ToolDescriptorV1::tool_id)
            .collect::<Vec<_>>();
        let registered_tool_ids = self.tool_ids();
        let executable_tool_ids = self.executable_tool_ids();
        let sandbox_root = policy
            .sandbox_root
            .clone()
            .or_else(|| self.sandbox_root_display());

        for descriptor in declarations {
            let tool_id = descriptor.tool_id();
            let registered = self.contains_tool_id(&tool_id);
            let executable = self.can_execute(&tool_id);
            let mut lifecycle = vec![ToolLifecycleStateV1::Declared];
            if registered {
                lifecycle.push(ToolLifecycleStateV1::Registered);
            }
            if executable {
                lifecycle.push(ToolLifecycleStateV1::Executable);
            }

            let gate = self.gate_descriptor(
                &descriptor,
                policy,
                exposed.len(),
                registered,
                executable,
                sandbox_root.as_deref(),
            );

            match gate.outcome {
                CapabilityGateOutcomeV1::Exposed => {
                    lifecycle.push(ToolLifecycleStateV1::ExposedThisTurn);
                    exposed.push(tool_id.clone());
                    provider_tool_schemas.push(ToolProviderSchemaV1::from_descriptor(&descriptor));
                }
                CapabilityGateOutcomeV1::Hidden => {
                    lifecycle.push(ToolLifecycleStateV1::Hidden);
                    hidden.push(tool_id.clone());
                }
                CapabilityGateOutcomeV1::Blocked => {
                    lifecycle.push(ToolLifecycleStateV1::Blocked);
                    blocked.push(tool_id.clone());
                }
            }

            if let Some(request) = gate.approval_request.clone() {
                approval_requests.push(request);
            }
            if let Some(permit_use_receipt) = gate.permit_use_receipt.clone() {
                permit_use_receipts.push(permit_use_receipt);
            }
            reason_codes.extend(gate.reason_codes.iter().cloned());
            decisions.push(CapabilityGateDecisionV1::for_tool(
                CapabilityGateDecisionDraftV1 {
                    tool_id,
                    outcome: gate.outcome,
                    lifecycle,
                    risk_class: descriptor.risk_class.clone(),
                    permit_required: requires_permit(&descriptor.risk_class),
                    executable_this_turn: executable,
                    sandbox_root: sandbox_root.clone(),
                    approval_request: gate.approval_request,
                    permit_grant_id: gate.permit_grant_id,
                    permit_use_receipt_id: gate
                        .permit_use_receipt
                        .map(|receipt| receipt.receipt_id),
                    reason_codes: gate.reason_codes,
                },
            ));
        }

        reason_codes.sort();
        reason_codes.dedup();
        let exposure_material = format!(
            "declared={declared:?}|registered={registered:?}|executable={executable_ids:?}|exposed={exposed:?}|hidden={hidden:?}|blocked={blocked:?}|sandbox={sandbox}",
            declared = declared_tool_ids,
            registered = registered_tool_ids,
            executable_ids = executable_tool_ids,
            sandbox = sandbox_root
                .as_ref()
                .cloned()
                .unwrap_or_else(|| "<none>".into()),
        );

        ToolExposureSetV1 {
            exposure_id: generated_artifact_id_from_material("tool-exposure", &exposure_material),
            declared_tool_ids,
            registered_tool_ids,
            executable_tool_ids,
            exposed_tool_ids: exposed,
            hidden_tool_ids: hidden,
            blocked_tool_ids: blocked,
            decisions,
            approval_requests,
            permit_use_receipts,
            provider_tool_schemas,
            sandbox_root,
            degraded: !self.construction_degradation_reasons.is_empty(),
            reason_codes,
            canonical_backpointers: vec![CanonicalBackpointerV1::owner_type(
                "llm-tool-runtime",
                "ToolExposurePlan",
                "canonical-tool-exposure-owner",
            )],
            reason: Some("policy-filtered exposure".into()),
        }
    }

    pub fn declared_not_registered_tool_ids(
        &self,
        declarations: &[ToolDescriptorV1],
    ) -> Vec<String> {
        declarations
            .iter()
            .map(ToolDescriptorV1::tool_id)
            .filter(|tool_id| !self.contains_tool_id(tool_id))
            .collect()
    }

    fn sandbox_root_display(&self) -> Option<String> {
        self.sandbox_root
            .as_ref()
            .map(|path| path.display().to_string())
    }

    fn gate_descriptor(
        &self,
        descriptor: &ToolDescriptorV1,
        policy: &ToolExposurePolicyV1,
        exposed_count: usize,
        registered: bool,
        executable: bool,
        sandbox_root: Option<&str>,
    ) -> GateDescriptorOutcome {
        let tool_id = descriptor.tool_id();
        if !registered {
            return GateDescriptorOutcome::hidden(vec![format!(
                "tool-declared-not-registered:{tool_id}"
            )]);
        }
        if descriptor.hidden {
            return GateDescriptorOutcome::hidden(vec![format!("tool-hidden:{tool_id}")]);
        }
        if policy
            .allowed_tool_ids
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&tool_id))
        {
            return GateDescriptorOutcome::hidden(vec![format!(
                "tool-not-allowed-this-turn:{tool_id}"
            )]);
        }
        if !policy.allowed_risk_classes.contains(&descriptor.risk_class) {
            return GateDescriptorOutcome::blocked(vec![format!(
                "risk-blocked:{}",
                descriptor.risk_class
            )]);
        }
        let mut permit_grant_id = None;
        let mut permit_use_receipt = None;
        if requires_permit(&descriptor.risk_class) {
            let permit_scope = self.permit_scope_for(&tool_id, sandbox_root);
            let Some(permit_scope) = permit_scope.as_deref() else {
                return GateDescriptorOutcome::blocked(vec![
                    "permit-scope-missing-sandbox-root".into(),
                    format!("permit-required:{}", descriptor.risk_class),
                ]);
            };
            let context = PermitCheckContextV1::new(
                tool_id.clone(),
                descriptor.risk_class.clone(),
                permit_scope,
            );
            match policy.permit_policy.decision_for_context(&context) {
                PermitDecisionV1::Allow => {
                    if let Some(receipt) = policy
                        .permit_policy
                        .permit_use_receipt_for_context(&context)
                    {
                        permit_grant_id = Some(receipt.permit_id.clone());
                        permit_use_receipt = Some(receipt);
                    }
                }
                PermitDecisionV1::RequiresApproval => {
                    let approval_request = policy
                        .permit_policy
                        .approval_request_for_context(&context)
                        .unwrap_or_else(|| {
                            ApprovalRequestV1::scoped(
                                tool_id.clone(),
                                descriptor.risk_class.clone(),
                                permit_scope,
                                "side-effect tool requires explicit scoped permit",
                            )
                        });
                    return GateDescriptorOutcome::blocked_with_approval(
                        vec![format!("permit-required:{}", descriptor.risk_class)],
                        approval_request,
                    );
                }
                PermitDecisionV1::Deny(reason) => {
                    return GateDescriptorOutcome::blocked(vec![format!("permit-denied:{reason}")]);
                }
            }
        }
        if descriptor.requires_native_tool_loop && !policy.native_tool_loop_available {
            return GateDescriptorOutcome::blocked(vec![format!(
                "route-requires-native-tool-loop:{tool_id}"
            )]);
        }
        if !executable {
            return GateDescriptorOutcome::hidden(vec![format!("tool-executor-missing:{tool_id}")]);
        }
        if policy.max_tools.is_some_and(|max| exposed_count >= max) {
            return GateDescriptorOutcome::hidden(vec!["max-tools-reached".into()]);
        }
        match (permit_use_receipt, permit_grant_id) {
            (Some(receipt), Some(grant_id)) => {
                GateDescriptorOutcome::exposed_with_permit(receipt, grant_id)
            }
            _ => GateDescriptorOutcome::exposed(),
        }
    }

    pub fn safe_coding_with_dispatchers(sandbox_root: impl AsRef<Path>) -> anyhow::Result<Self> {
        let mut registry = ToolRegistryV1::default();
        for (descriptor, enabled) in safe_coding_tool_plan() {
            match descriptor.tool_id().as_str() {
                "aidens:repo-read:1" => {
                    registry.register_enabled_with_repo_read_dispatcher(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                    )?;
                }
                "aidens:repo-list:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::RepoList { sandbox_root },
                    )?;
                }
                "aidens:file-stat:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::FileStat { sandbox_root },
                    )?;
                }
                "aidens:repo-search:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::RepoSearch { sandbox_root },
                    )?;
                }
                "aidens:patch-propose:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::PatchPropose { sandbox_root },
                    )?;
                }
                "aidens:patch-apply:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::PatchApply { sandbox_root },
                    )?;
                }
                "aidens:run-checks:1" => {
                    registry.register_enabled_with_executor(
                        descriptor,
                        enabled,
                        sandbox_root.as_ref(),
                        |sandbox_root| ToolExecutorV1::RunChecks { sandbox_root },
                    )?;
                }
                _ => {
                    registry.register_enabled(descriptor, enabled);
                }
            }
        }
        Ok(registry)
    }
}

pub fn safe_coding_registry() -> ToolRegistryV1 {
    let mut registry = ToolRegistryV1::default();
    for (descriptor, enabled) in safe_coding_tool_plan() {
        registry.register_enabled(descriptor, enabled);
    }
    registry
}

pub fn safe_coding_registry_for_current_dir() -> ToolRegistryV1 {
    safe_coding_registry_for_sandbox_root(".")
}

fn safe_coding_registry_for_sandbox_root(root: impl AsRef<Path>) -> ToolRegistryV1 {
    ToolRegistryV1::safe_coding_with_dispatchers(root.as_ref()).unwrap_or_else(|error| {
        let mut registry = safe_coding_registry();
        registry.construction_degradation_reasons.push(format!(
            "safe-coding dispatcher construction failed for sandbox root {}: {error}",
            root.as_ref().display()
        ));
        registry
    })
}

/// Registry for a bundle list. The web tools, when enabled, use the provider
/// named by `AIDENS_WEB_PROVIDER`, or Keenable by default; see
/// [`registry_from_enabled_bundles_with_web_provider_id`].
pub fn registry_from_enabled_bundles(
    enabled_bundles: &[String],
    sandbox_root: Option<&str>,
) -> ToolRegistryV1 {
    registry_from_enabled_bundles_with_web_provider_id(enabled_bundles, sandbox_root, None)
}

/// Registry for a bundle list, with the web provider chosen by id (config's
/// `tools.web_provider`), falling back to `AIDENS_WEB_PROVIDER` and then to
/// Keenable. If the provider cannot be selected or built, the web tools are
/// declared without an executor and the reason is recorded as a construction
/// degradation; they never fall back to another provider.
pub fn registry_from_enabled_bundles_with_web_provider_id(
    enabled_bundles: &[String],
    sandbox_root: Option<&str>,
    web_provider_id: Option<&str>,
) -> ToolRegistryV1 {
    let mut registry = local_registry_from_enabled_bundles(enabled_bundles, sandbox_root);
    if web_tool_bundles_enabled(enabled_bundles) {
        let registered = web_provider_from_config(web_provider_id)
            .and_then(|provider| registry.register_web_tools(provider, enabled_bundles));
        if let Err(error) = registered {
            for descriptor in web_tool_declarations(enabled_bundles) {
                registry.register_enabled(descriptor, true);
            }
            registry
                .construction_degradation_reasons
                .push(format!("{}: {error}", error.reason_code()));
        }
    }
    registry
}

/// Same as [`registry_from_enabled_bundles`], with the web provider given by
/// the caller (for example Keenable over a mock transport, or another engine).
pub fn registry_from_enabled_bundles_with_web_provider(
    enabled_bundles: &[String],
    sandbox_root: Option<&str>,
    provider: Arc<dyn WebSearchProvider>,
) -> Result<ToolRegistryV1, WebProviderSelectionError> {
    let mut registry = local_registry_from_enabled_bundles(enabled_bundles, sandbox_root);
    registry.register_web_tools(provider, enabled_bundles)?;
    Ok(registry)
}

fn local_registry_from_enabled_bundles(
    enabled_bundles: &[String],
    sandbox_root: Option<&str>,
) -> ToolRegistryV1 {
    if !enabled_bundles.iter().any(|bundle| {
        matches!(
            bundle.as_str(),
            "safe-coding"
                | "repo-read"
                | "repo-list"
                | "file-stat"
                | "repo-search"
                | "patch-propose"
                | "patch-apply"
                | "run-checks"
        )
    }) {
        return ToolRegistryV1::default();
    }

    sandbox_root
        .and_then(|root| ToolRegistryV1::safe_coding_with_dispatchers(root).ok())
        .unwrap_or_else(safe_coding_registry)
}

#[derive(Debug, Clone)]
pub struct ToolDispatcher {
    registry: ToolRegistryV1,
    permit_policy: PermitPolicyV1,
}

impl ToolDispatcher {
    pub fn new(registry: ToolRegistryV1) -> Self {
        Self {
            registry,
            permit_policy: PermitPolicyV1::default(),
        }
    }

    pub fn with_permit_policy(mut self, permit_policy: PermitPolicyV1) -> Self {
        self.permit_policy = permit_policy;
        self
    }

    pub async fn invoke(
        &self,
        tool_id: &str,
        input: Value,
    ) -> anyhow::Result<ToolInvocationOutcome> {
        let Some(descriptor) = self.registry.descriptor(tool_id) else {
            let receipt = ToolInvocationReportV1::started(tool_id, input)
                .complete_failure("tool-not-registered");
            return Err(ToolInvocationError::new(
                format!("tool '{tool_id}' is not registered"),
                receipt,
            )
            .into());
        };

        let mut receipt = ToolInvocationReportV1::started(tool_id, input.clone());
        let schema_validation = validate_tool_input_with_canonical_runtime(descriptor, &input);
        if !schema_validation.valid {
            let failed = receipt
                .with_schema_validation(schema_validation.receipt_id.clone())
                .complete_failure("schema-validation-failed");
            return Err(ToolInvocationError::new(
                format!("tool '{tool_id}' input failed schema validation"),
                failed,
            )
            .with_schema_validation_receipt(schema_validation)
            .into());
        }

        let sandbox_scope = self.sandbox_scope_for(tool_id);
        let permit_context = PermitCheckContextV1::new(
            tool_id.to_string(),
            descriptor.risk_class.clone(),
            sandbox_scope.clone(),
        );
        let mut permit_use_receipt = None;
        if let Some(grant) = self.permit_policy.grant_for_context(&permit_context) {
            receipt = receipt.with_permit_grant(grant.permit_id.clone());
            let use_receipt = PermitUseReportV1::allowed(
                grant,
                tool_id.to_string(),
                sandbox_scope.clone(),
                None,
                None,
            );
            receipt = receipt.with_permit_use(use_receipt.receipt_id.clone());
            permit_use_receipt = Some(use_receipt);
        }

        if requires_permit(&descriptor.risk_class) {
            match self.permit_policy.decision_for_context(&permit_context) {
                PermitDecisionV1::Allow => {}
                PermitDecisionV1::RequiresApproval => {
                    let approval_request = self
                        .permit_policy
                        .approval_request_for_context(&permit_context)
                        .unwrap_or_else(|| {
                            ApprovalRequestV1::scoped(
                                tool_id.to_string(),
                                descriptor.risk_class.clone(),
                                sandbox_scope.clone(),
                                "side-effect tool requires explicit scoped permit",
                            )
                        });
                    let failed = receipt
                        .with_approval_request(approval_request.request_id.clone())
                        .complete_failure(format!("permit-required:{}", descriptor.risk_class));
                    return Err(ToolInvocationError::new(
                        format!(
                            "tool '{tool_id}' requires explicit permit for {}",
                            descriptor.risk_class
                        ),
                        failed,
                    )
                    .with_approval_request(approval_request)
                    .into());
                }
                PermitDecisionV1::Deny(reason) => {
                    let failed = receipt.complete_failure(format!("permit-denied:{reason}"));
                    return Err(ToolInvocationError::new(
                        format!("tool '{tool_id}' permit denied: {reason}"),
                        failed,
                    )
                    .into());
                }
            }
        }

        let Some(executor) = self.registry.executors.get(tool_id) else {
            let failed = receipt.complete_failure("tool-executor-missing");
            return Err(ToolInvocationError::new(
                format!("tool '{tool_id}' is registered but not executable this turn"),
                failed,
            )
            .into());
        };

        match executor {
            ToolExecutorV1::RepoRead { sandbox_root } => {
                if !descriptor.read_only
                    || !matches!(
                        &descriptor.risk_class,
                        CanonicalToolSideEffectClass::ReadOnly
                    )
                {
                    let failed = receipt.complete_failure("read-only-executor-risk-mismatch");
                    return Err(ToolInvocationError::new(
                        format!("tool '{tool_id}' is blocked by read-only executor policy"),
                        failed,
                    )
                    .into());
                }
                self.invoke_executor(tool_id, receipt, permit_use_receipt, || {
                    repo_read(sandbox_root, &input)
                })
            }
            ToolExecutorV1::RepoList { sandbox_root } => self.invoke_read_only_executor(
                tool_id,
                descriptor,
                receipt,
                permit_use_receipt,
                || repo_list(sandbox_root, &input),
            ),
            ToolExecutorV1::FileStat { sandbox_root } => self.invoke_read_only_executor(
                tool_id,
                descriptor,
                receipt,
                permit_use_receipt,
                || file_stat(sandbox_root, &input),
            ),
            ToolExecutorV1::RepoSearch { sandbox_root } => self.invoke_read_only_executor(
                tool_id,
                descriptor,
                receipt,
                permit_use_receipt,
                || repo_search(sandbox_root, &input),
            ),
            ToolExecutorV1::PatchPropose { sandbox_root } => self.invoke_read_only_executor(
                tool_id,
                descriptor,
                receipt,
                permit_use_receipt,
                || patch_propose(sandbox_root, &input),
            ),
            ToolExecutorV1::PatchApply { sandbox_root } => {
                let permit_grant_id = receipt.permit_grant_id.clone();
                let permit_use_receipt_id = receipt.permit_use_receipt_id.clone();
                self.invoke_executor(tool_id, receipt, permit_use_receipt, || {
                    patch_apply(sandbox_root, &input, permit_grant_id, permit_use_receipt_id)
                })
            }
            ToolExecutorV1::RunChecks { sandbox_root } => {
                let permit_grant_id = receipt.permit_grant_id.clone();
                let permit_use_receipt_id = receipt.permit_use_receipt_id.clone();
                self.invoke_executor(tool_id, receipt, permit_use_receipt, || {
                    run_checks(sandbox_root, &input, permit_grant_id, permit_use_receipt_id)
                })
            }
            ToolExecutorV1::PatchVerify {
                sandbox_root,
                verifier,
            } => {
                let result = patch_verify::patch_verify(sandbox_root, verifier, &input).await;
                self.finish_invocation(tool_id, receipt, permit_use_receipt, result)
            }
            ToolExecutorV1::WebSearch { provider } => {
                network_executor_guard(tool_id, descriptor, &receipt)?;
                let result = web_search(provider.as_ref(), &input).await;
                self.finish_invocation(tool_id, receipt, permit_use_receipt, result)
            }
            ToolExecutorV1::WebFetch { provider } => {
                network_executor_guard(tool_id, descriptor, &receipt)?;
                let result = web_fetch(provider.as_ref(), &input).await;
                self.finish_invocation(tool_id, receipt, permit_use_receipt, result)
            }
        }
    }

    fn invoke_read_only_executor(
        &self,
        tool_id: &str,
        descriptor: &ToolDescriptorV1,
        receipt: ToolInvocationReportV1,
        permit_use_receipt: Option<PermitUseReportV1>,
        execute: impl FnOnce() -> anyhow::Result<Value>,
    ) -> anyhow::Result<ToolInvocationOutcome> {
        if !descriptor.read_only
            || !matches!(
                &descriptor.risk_class,
                CanonicalToolSideEffectClass::ReadOnly
            )
        {
            let failed = receipt.complete_failure("read-only-executor-risk-mismatch");
            return Err(ToolInvocationError::new(
                format!("tool '{tool_id}' is blocked by read-only executor policy"),
                failed,
            )
            .into());
        }
        self.invoke_executor(tool_id, receipt, permit_use_receipt, execute)
    }

    fn invoke_executor(
        &self,
        tool_id: &str,
        receipt: ToolInvocationReportV1,
        permit_use_receipt: Option<PermitUseReportV1>,
        execute: impl FnOnce() -> anyhow::Result<Value>,
    ) -> anyhow::Result<ToolInvocationOutcome> {
        self.finish_invocation(tool_id, receipt, permit_use_receipt, execute())
    }

    fn finish_invocation(
        &self,
        tool_id: &str,
        receipt: ToolInvocationReportV1,
        permit_use_receipt: Option<PermitUseReportV1>,
        result: anyhow::Result<Value>,
    ) -> anyhow::Result<ToolInvocationOutcome> {
        match result {
            Ok(output) => {
                let receipt = receipt.complete_success(output.clone());
                Ok(ToolInvocationOutcome {
                    output,
                    receipt,
                    permit_use_receipt,
                })
            }
            Err(error) => {
                let failed = if let Some(receipt_failure) =
                    error.downcast_ref::<ReceiptBearingToolFailure>()
                {
                    receipt.complete_failure_with_output(
                        receipt_failure.reason_code.clone(),
                        receipt_failure.output.clone(),
                    )
                } else {
                    let reason = executor_reason_code(error.to_string());
                    receipt.complete_failure(reason)
                };
                Err(ToolInvocationError::new(
                    format!("tool '{tool_id}' execution failed: {error}"),
                    failed,
                )
                .into())
            }
        }
    }

    fn sandbox_scope_for(&self, tool_id: &str) -> String {
        const UNKNOWN_SANDBOX_SCOPE: &str = "unknown-sandbox-root";
        self.registry
            .executors
            .get(tool_id)
            .map(|executor| match executor {
                ToolExecutorV1::RepoRead { sandbox_root }
                | ToolExecutorV1::RepoList { sandbox_root }
                | ToolExecutorV1::FileStat { sandbox_root }
                | ToolExecutorV1::RepoSearch { sandbox_root }
                | ToolExecutorV1::PatchPropose { sandbox_root }
                | ToolExecutorV1::PatchApply { sandbox_root }
                | ToolExecutorV1::RunChecks { sandbox_root }
                | ToolExecutorV1::PatchVerify { sandbox_root, .. } => {
                    sandbox_root.display().to_string()
                }
                ToolExecutorV1::WebSearch { provider } | ToolExecutorV1::WebFetch { provider } => {
                    provider.permit_scope()
                }
            })
            .or_else(|| self.registry.sandbox_root_display())
            .unwrap_or_else(|| UNKNOWN_SANDBOX_SCOPE.into())
    }
}

#[derive(Debug, Clone)]
pub struct ToolInvocationOutcome {
    pub output: Value,
    pub receipt: ToolInvocationReportV1,
    pub permit_use_receipt: Option<PermitUseReportV1>,
}

impl ToolInvocationOutcome {
    pub fn output_text(&self) -> String {
        self.output
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| self.output.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct ToolInvocationError {
    message: String,
    receipt: ToolInvocationReportV1,
    approval_request: Option<ApprovalRequestV1>,
    schema_validation_receipt: Option<SchemaValidationReportV1>,
}

impl ToolInvocationError {
    pub fn new(message: String, receipt: ToolInvocationReportV1) -> Self {
        Self {
            message,
            receipt,
            approval_request: None,
            schema_validation_receipt: None,
        }
    }

    pub fn receipt(&self) -> &ToolInvocationReportV1 {
        &self.receipt
    }

    pub fn approval_request(&self) -> Option<&ApprovalRequestV1> {
        self.approval_request.as_ref()
    }

    pub fn schema_validation_receipt(&self) -> Option<&SchemaValidationReportV1> {
        self.schema_validation_receipt.as_ref()
    }

    pub fn with_approval_request(mut self, approval_request: ApprovalRequestV1) -> Self {
        self.approval_request = Some(approval_request);
        self
    }

    pub fn with_schema_validation_receipt(
        mut self,
        schema_validation_receipt: SchemaValidationReportV1,
    ) -> Self {
        self.schema_validation_receipt = Some(schema_validation_receipt);
        self
    }
}

impl fmt::Display for ToolInvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.receipt.reason_codes.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(
                f,
                "{} [{}]",
                self.message,
                self.receipt.reason_codes.join(",")
            )
        }
    }
}

impl std::error::Error for ToolInvocationError {}

#[derive(Debug, Clone)]
struct ReceiptBearingToolFailure {
    message: String,
    reason_code: String,
    output: Value,
}

impl fmt::Display for ReceiptBearingToolFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReceiptBearingToolFailure {}

/// Network executors only run tools declared with the network (analysis) risk class.
fn network_executor_guard(
    tool_id: &str,
    descriptor: &ToolDescriptorV1,
    receipt: &ToolInvocationReportV1,
) -> anyhow::Result<()> {
    if descriptor.read_only
        || !matches!(
            &descriptor.risk_class,
            CanonicalToolSideEffectClass::Analysis
        )
    {
        let failed = receipt
            .clone()
            .complete_failure("network-executor-risk-mismatch");
        return Err(ToolInvocationError::new(
            format!("tool '{tool_id}' is blocked by network executor policy"),
            failed,
        )
        .into());
    }
    Ok(())
}

fn executor_reason_code(error: String) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("traversal") {
        "sandbox-path-traversal-denied".into()
    } else if lower.contains("hardlink") {
        "sandbox-hardlink-denied".into()
    } else if lower.contains("sensitive prefix") {
        "sandbox-sensitive-prefix-denied".into()
    } else if lower.contains("hidden or sensitive component") {
        "sandbox-hidden-component-denied".into()
    } else if lower.contains("escape") || lower.contains("outside sandbox") {
        "sandbox-escape-denied".into()
    } else if lower.contains("command-not-allowed") {
        "command-not-allowed-by-policy".into()
    } else if lower.contains("patch") {
        "patch-apply-failed".into()
    } else {
        "tool-executor-failed".into()
    }
}

#[cfg(test)]
mod patch_verify_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod untrusted_tests;

#[cfg(test)]
mod web_tests;
