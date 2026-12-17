//! Memory-agent profile: an agent that remembers across runs through the canonical
//! `semantic-memory` stack. AiDENs never owns memory truth; it reads through
//! `aidens-memory-kit`, and every memory write needs an explicit permit.

use aidens_contracts::{
    AiDENsAppPlanV1, CanonicalToolSideEffectClass, MemoryModeV1, ReportLevelV1, RiskDisclosureV1,
};

pub const PROFILE_ID: &str = "memory-agent";
pub const SUPPORT_TIER: &str = "supported-local";
pub const NON_GOAL: &str = "not a canonical memory truth owner";

/// Tool bundles this profile turns on. Every one is read-only.
pub const ENABLED_TOOL_BUNDLES: &[&str] = &["repo-read", "repo-list", "file-stat", "repo-search"];

/// Tool bundles this profile keeps off.
pub const DISABLED_TOOL_BUNDLES: &[&str] = &[
    "memory-write-auto",
    "patch-apply",
    "run-checks",
    "shell-auto",
    "network-auto",
    "file-write-auto",
    "dangerous-auto-approval",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMemoryStatus {
    pub enabled: bool,
    pub note: String,
}

impl Default for ProfileMemoryStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            note: format!(
                "{PROFILE_ID}: {SUPPORT_TIER}; memory writes go to semantic-memory under an explicit permit; {NON_GOAL}"
            ),
        }
    }
}

pub fn memory_agent_plan(app_id: impl Into<String>) -> AiDENsAppPlanV1 {
    AiDENsAppPlanV1 {
        app_id: app_id.into(),
        profile_id: PROFILE_ID.into(),
        provider_required: true,
        memory_mode: MemoryModeV1::Required,
        receipt_level: ReportLevelV1::Full,
        dangerous_auto_approval: false,
        risk_disclosures: [
            (
                CanonicalToolSideEffectClass::Write,
                "memory writes go to semantic-memory and require an explicit permit",
            ),
            (
                CanonicalToolSideEffectClass::Analysis,
                "network access requires an explicit permit",
            ),
        ]
        .into_iter()
        .map(|(risk_class, reason)| RiskDisclosureV1 {
            risk_class,
            granted_by_default: false,
            permit_required: true,
            reason: reason.into(),
        })
        .collect(),
        enabled_tool_bundles: ENABLED_TOOL_BUNDLES.iter().map(|b| (*b).into()).collect(),
        disabled_tool_bundles: DISABLED_TOOL_BUNDLES.iter().map(|b| (*b).into()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_validates_and_grants_no_risky_capability_by_default() {
        let plan = memory_agent_plan("agent");
        assert!(plan.validate().is_ok());
        assert_eq!(plan.profile_id, PROFILE_ID);
        assert!(!plan.dangerous_auto_approval);
        assert!(!plan.risk_disclosures.is_empty());
        assert!(plan
            .risk_disclosures
            .iter()
            .all(|risk| !risk.granted_by_default && risk.permit_required));
    }

    #[test]
    fn enabled_and_disabled_bundles_do_not_overlap() {
        let plan = memory_agent_plan("agent");
        assert!(plan
            .enabled_tool_bundles
            .iter()
            .all(|bundle| !plan.disabled_tool_bundles.contains(bundle)));
        for side_effect_bundle in ["patch-apply", "run-checks", "shell-auto", "network-auto"] {
            assert!(!plan
                .enabled_tool_bundles
                .contains(&side_effect_bundle.to_string()));
        }
        assert!(plan
            .disabled_tool_bundles
            .contains(&"dangerous-auto-approval".to_string()));
    }

    #[test]
    fn status_names_tier_and_limit() {
        let status = ProfileMemoryStatus::default();
        assert!(status.enabled);
        assert!(status.note.contains(SUPPORT_TIER));
        assert!(status.note.contains(NON_GOAL));
    }

    #[test]
    fn memory_profile_requires_memory_and_keeps_memory_writes_permit_gated() {
        let plan = memory_agent_plan("agent");
        assert_eq!(plan.memory_mode, MemoryModeV1::Required);
        assert!(plan
            .disabled_tool_bundles
            .contains(&"memory-write-auto".to_string()));
        assert!(plan
            .risk_disclosures
            .iter()
            .any(|risk| risk.risk_class == CanonicalToolSideEffectClass::Write));
    }
}
