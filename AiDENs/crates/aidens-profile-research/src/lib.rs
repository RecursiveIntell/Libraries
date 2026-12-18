//! Research-workbench profile: scope a question, gather sources with read-only
//! tools and Keenable web search, then write a cited report. Findings are kept
//! in memory when it is configured.
//!
//! This is the only profile that turns on network tools. `web-search` and
//! `web-fetch` send the query or the URLs to Keenable (`api.keenable.ai`), so
//! each call needs an explicit permit scoped to that endpoint. Keyless use is
//! free with an hourly cap; a free `KEENABLE_API_KEY` raises the cap.
//! Keenable is the default provider behind `aidens_tool_kit::WebSearchProvider`;
//! `tools.web_provider` or `AIDENS_WEB_PROVIDER` selects another, whose own
//! endpoint then becomes the permit scope.

use aidens_contracts::{
    AiDENsAppPlanV1, CanonicalToolSideEffectClass, MemoryModeV1, ReportLevelV1, RiskDisclosureV1,
};

pub const PROFILE_ID: &str = "research-workbench";
pub const SUPPORT_TIER: &str = "starter-local";
pub const NON_GOAL: &str =
    "web results are leads, not verified citations; Keenable is the default and only built-in search provider";

/// Network tool bundles. Queries and URLs leave the machine for Keenable,
/// and every call needs a permit scoped to the Keenable endpoint.
pub const NETWORK_TOOL_BUNDLES: &[&str] = &["web-search", "web-fetch"];

/// Read-only local tool bundles.
pub const LOCAL_TOOL_BUNDLES: &[&str] = &["repo-read", "repo-list", "file-stat", "repo-search"];

/// Tool bundles this profile turns on: the read-only local tools, then the
/// permit-gated network tools.
pub const ENABLED_TOOL_BUNDLES: &[&str] = &[
    "repo-read",
    "repo-list",
    "file-stat",
    "repo-search",
    "web-search",
    "web-fetch",
];

/// Tool bundles this profile keeps off. `network-auto` stays off: web tools
/// never run without a permit.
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
                "{PROFILE_ID}: {SUPPORT_TIER}; read-only local sources plus Keenable web search and fetch (queries leave the machine, each call needs a permit), full receipts for citation provenance; {NON_GOAL}"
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
                "web-search and web-fetch send queries and URLs to Keenable (api.keenable.ai); each call requires an explicit permit scoped to that endpoint",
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
        for side_effect_bundle in [
            "patch-apply",
            "patch-propose",
            "run-checks",
            "shell-auto",
            "network-auto",
            "file-write-auto",
        ] {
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
        let network = plan
            .risk_disclosures
            .iter()
            .find(|risk| risk.risk_class == CanonicalToolSideEffectClass::Analysis)
            .expect("research plan discloses its network risk");
        assert!(network.permit_required && !network.granted_by_default);
        assert!(network.reason.contains("api.keenable.ai"));
    }

    #[test]
    fn research_profile_enables_keenable_web_tools_and_local_reads() {
        let plan = research_workbench_plan("agent");
        let expected = LOCAL_TOOL_BUNDLES
            .iter()
            .chain(NETWORK_TOOL_BUNDLES)
            .map(|bundle| (*bundle).to_string())
            .collect::<Vec<_>>();
        assert_eq!(plan.enabled_tool_bundles, expected);
        assert_eq!(ENABLED_TOOL_BUNDLES.len(), expected.len());
        let status = ProfileResearchStatus::default();
        assert!(status.note.contains("Keenable"));
        assert!(status.note.contains("permit"));
    }
}
