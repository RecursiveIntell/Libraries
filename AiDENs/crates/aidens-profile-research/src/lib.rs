//! Research-workbench profile: scope a question, gather sources with read-only
//! tools, then write a cited report. Findings are kept in memory when it is
//! configured. Network access stays off unless a permit grants it, and AiDENs
//! ships no web-search tool yet, so local files are the default sources.

use aidens_contracts::{
    AiDENsAppPlanV1, CanonicalToolSideEffectClass, MemoryModeV1, ReportLevelV1, RiskDisclosureV1,
};

pub const PROFILE_ID: &str = "research-workbench";
pub const SUPPORT_TIER: &str = "starter-local";
pub const NON_GOAL: &str = "no built-in web search; network sources need an explicit permit";

/// Tool bundles this profile turns on. Every one is read-only.
pub const ENABLED_TOOL_BUNDLES: &[&str] = &["repo-read", "repo-list", "file-stat", "repo-search"];

/// Tool bundles this profile keeps off.
pub const DISABLED_TOOL_BUNDLES: &[&str] = &[
    "patch-apply",
    "run-checks",
    "shell-auto",
    "network-auto",
    "file-write-auto",
    "dangerous-auto-approval",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileResearchStatus {
    pub enabled: bool,
    pub note: String,
}

impl Default for ProfileResearchStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            note: format!(
                "{PROFILE_ID}: {SUPPORT_TIER}; read-only sources, full receipts for citation provenance; {NON_GOAL}"
            ),
        }
    }
}

pub fn research_workbench_plan(app_id: impl Into<String>) -> AiDENsAppPlanV1 {
    AiDENsAppPlanV1 {
        app_id: app_id.into(),
        profile_id: PROFILE_ID.into(),
        provider_required: true,
        memory_mode: MemoryModeV1::Optional,
        receipt_level: ReportLevelV1::Full,
        dangerous_auto_approval: false,
        risk_disclosures: [
            (
                CanonicalToolSideEffectClass::Analysis,
                "network access for outside sources requires an explicit permit",
            ),
            (
                CanonicalToolSideEffectClass::Write,
                "saving findings to memory requires an explicit permit",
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
        let plan = research_workbench_plan("agent");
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
        let plan = research_workbench_plan("agent");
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
        let status = ProfileResearchStatus::default();
        assert!(status.enabled);
        assert!(status.note.contains(SUPPORT_TIER));
        assert!(status.note.contains(NON_GOAL));
    }

    #[test]
    fn research_profile_keeps_full_receipts_and_network_behind_a_permit() {
        let plan = research_workbench_plan("agent");
        assert_eq!(plan.receipt_level, ReportLevelV1::Full);
        assert!(plan
            .disabled_tool_bundles
            .contains(&"network-auto".to_string()));
        assert!(plan
            .risk_disclosures
            .iter()
            .any(|risk| risk.risk_class == CanonicalToolSideEffectClass::Analysis));
    }
}
