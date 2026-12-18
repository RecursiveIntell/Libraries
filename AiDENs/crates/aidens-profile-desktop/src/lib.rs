//! Desktop-assistant profile: an interactive local assistant with a person at
//! the keyboard. It can read and search local files and propose changes, but it
//! never applies them on its own. The `aidens-desktop` crate is the local app
//! for inspecting runs and deciding approvals; the agent runner does not accept
//! this profile yet, so this plan is not something an agent can run under.

use aidens_contracts::{
    AiDENsAppPlanV1, CanonicalToolSideEffectClass, MemoryModeV1, ReportLevelV1, RiskDisclosureV1,
};

pub const PROFILE_ID: &str = "desktop-assistant";
pub const SUPPORT_TIER: &str = "starter-local";
pub const NON_GOAL: &str = "the agent runner does not accept this profile yet";

/// Tool bundles this profile turns on. Every one is read-only.
pub const ENABLED_TOOL_BUNDLES: &[&str] = &[
    "repo-read",
    "repo-list",
    "file-stat",
    "repo-search",
    "patch-propose",
];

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
pub struct ProfileDesktopStatus {
    pub enabled: bool,
    pub note: String,
}

impl Default for ProfileDesktopStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            note: format!(
                "{PROFILE_ID}: {SUPPORT_TIER}; reads and proposes; applying changes needs an explicit permit; {NON_GOAL}"
            ),
        }
    }
}

pub fn desktop_assistant_plan(app_id: impl Into<String>) -> AiDENsAppPlanV1 {
    AiDENsAppPlanV1 {
        app_id: app_id.into(),
        profile_id: PROFILE_ID.into(),
        provider_required: true,
        memory_mode: MemoryModeV1::Optional,
        receipt_level: ReportLevelV1::Standard,
        dangerous_auto_approval: false,
        risk_disclosures: [
            (
                CanonicalToolSideEffectClass::Write,
                "applying a proposed change requires an explicit permit",
            ),
            (
                CanonicalToolSideEffectClass::Admin,
                "shell execution requires an explicit permit",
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
        let plan = desktop_assistant_plan("agent");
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
        let plan = desktop_assistant_plan("agent");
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
        let status = ProfileDesktopStatus::default();
        assert!(status.enabled);
        assert!(status.note.contains(SUPPORT_TIER));
        assert!(status.note.contains(NON_GOAL));
    }

    #[test]
    fn desktop_profile_can_propose_but_not_apply_changes() {
        let plan = desktop_assistant_plan("agent");
        assert!(plan
            .enabled_tool_bundles
            .contains(&"patch-propose".to_string()));
        assert!(plan
            .disabled_tool_bundles
            .contains(&"patch-apply".to_string()));
    }
}
