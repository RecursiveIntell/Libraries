//! Autonomous-daemon profile: unattended runs started by schedules, recurring
//! schedules and wake signals through `aidens-daemon-kit`. Nobody is present to
//! approve, so the profile exposes read-only tools only, keeps every side-effect
//! class behind a permit, and relies on queue safe mode to quarantine risky jobs.

use aidens_contracts::{
    AiDENsAppPlanV1, CanonicalToolSideEffectClass, MemoryModeV1, ReportLevelV1, RiskDisclosureV1,
};

pub const PROFILE_ID: &str = "autonomous-daemon";
pub const SUPPORT_TIER: &str = "supported-local/safe-mode";
pub const NON_GOAL: &str = "not broad autonomous operation; side effects never run unattended";

/// Tool bundles this profile turns on. Every one is read-only.
pub const ENABLED_TOOL_BUNDLES: &[&str] = &["repo-read", "repo-list", "file-stat", "repo-search"];

/// Tool bundles this profile keeps off.
pub const DISABLED_TOOL_BUNDLES: &[&str] = &[
    "patch-apply",
    "run-checks",
    "shell-auto",
    "network-auto",
    "file-write-auto",
    "schedule-auto",
    "dangerous-auto-approval",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDaemonStatus {
    pub enabled: bool,
    pub note: String,
}

impl Default for ProfileDaemonStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            note: format!(
                "{PROFILE_ID}: {SUPPORT_TIER}; read-only tools only while unattended; risky jobs quarantine in safe mode; {NON_GOAL}"
            ),
        }
    }
}

pub fn autonomous_daemon_plan(app_id: impl Into<String>) -> AiDENsAppPlanV1 {
    AiDENsAppPlanV1 {
        app_id: app_id.into(),
        profile_id: PROFILE_ID.into(),
        provider_required: true,
        memory_mode: MemoryModeV1::Disabled,
        receipt_level: ReportLevelV1::Full,
        dangerous_auto_approval: false,
        risk_disclosures: [
            (
                CanonicalToolSideEffectClass::Write,
                "unattended file or memory writes require a pre-issued explicit permit",
            ),
            (
                CanonicalToolSideEffectClass::Admin,
                "shell commands and schedule changes require an explicit permit",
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
        let plan = autonomous_daemon_plan("agent");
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
        let plan = autonomous_daemon_plan("agent");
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
        let status = ProfileDaemonStatus::default();
        assert!(status.enabled);
        assert!(status.note.contains(SUPPORT_TIER));
        assert!(status.note.contains(NON_GOAL));
    }

    #[test]
    fn daemon_profile_is_read_only_and_memoryless_while_unattended() {
        let plan = autonomous_daemon_plan("agent");
        assert_eq!(plan.memory_mode, MemoryModeV1::Disabled);
        assert_eq!(plan.receipt_level, ReportLevelV1::Full);
        assert!(!plan
            .enabled_tool_bundles
            .contains(&"patch-propose".to_string()));
        for class in [
            CanonicalToolSideEffectClass::Write,
            CanonicalToolSideEffectClass::Admin,
            CanonicalToolSideEffectClass::Analysis,
        ] {
            assert!(plan
                .risk_disclosures
                .iter()
                .any(|risk| risk.risk_class == class && risk.permit_required));
        }
    }
}
