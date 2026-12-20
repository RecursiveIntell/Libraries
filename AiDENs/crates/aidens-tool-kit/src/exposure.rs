use aidens_contracts::{CanonicalToolSideEffectClass, ProviderRouteReportV1};
use aidens_permit_kit::PermitPolicyV1;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExposurePolicyV1 {
    pub allowed_tool_ids: Option<BTreeSet<String>>,
    pub allowed_risk_classes: BTreeSet<CanonicalToolSideEffectClass>,
    pub max_tools: Option<usize>,
    pub native_tool_loop_available: bool,
    pub permit_policy: PermitPolicyV1,
    pub sandbox_root: Option<String>,
}

impl ToolExposurePolicyV1 {
    pub fn read_only_default() -> Self {
        Self {
            allowed_tool_ids: None,
            allowed_risk_classes: BTreeSet::from([CanonicalToolSideEffectClass::ReadOnly]),
            max_tools: Some(16),
            native_tool_loop_available: false,
            permit_policy: PermitPolicyV1::default(),
            sandbox_root: None,
        }
    }

    pub fn coding_agent_default() -> Self {
        Self {
            allowed_tool_ids: None,
            allowed_risk_classes: BTreeSet::from([
                CanonicalToolSideEffectClass::ReadOnly,
                CanonicalToolSideEffectClass::Write,
                CanonicalToolSideEffectClass::Admin,
            ]),
            max_tools: Some(16),
            native_tool_loop_available: false,
            permit_policy: PermitPolicyV1::default(),
            sandbox_root: None,
        }
    }

    pub fn for_provider_route(mut self, route: &ProviderRouteReportV1) -> Self {
        self.native_tool_loop_available = route.native_tool_loop;
        self
    }

    pub fn with_permit_policy(mut self, permit_policy: PermitPolicyV1) -> Self {
        self.permit_policy = permit_policy;
        self
    }

    pub fn with_sandbox_root(mut self, sandbox_root: impl Into<String>) -> Self {
        self.sandbox_root = Some(sandbox_root.into());
        self
    }
}

impl ToolExposurePolicyV1 {
    /// Read-only tools plus permit-gated network tools: the research profile's policy.
    pub fn research_default() -> Self {
        Self::read_only_default().allowing_network_tools()
    }

    /// Let network (analysis-class) tools through the risk filter. They are
    /// still blocked until a permit scoped to their endpoint is granted.
    pub fn allowing_network_tools(mut self) -> Self {
        self.allowed_risk_classes
            .insert(CanonicalToolSideEffectClass::Analysis);
        self
    }

    /// Apply [`Self::allowing_network_tools`] only when the bundle list turns
    /// on a network tool; otherwise the policy is unchanged.
    pub fn allowing_network_tools_for_bundles(self, enabled_bundles: &[String]) -> Self {
        if crate::web_tool_bundles_enabled(enabled_bundles) {
            self.allowing_network_tools()
        } else {
            self
        }
    }
}
