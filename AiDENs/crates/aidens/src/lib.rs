//! Public umbrella crate for AiDENs.

/// Starter profiles. Each one is a plan and a status; none grants a risky
/// capability by default.
pub mod profiles {
    pub use aidens_profile_coding as coding;
    pub use aidens_profile_daemon as daemon;
    pub use aidens_profile_desktop as desktop;
    pub use aidens_profile_memory as memory;
    pub use aidens_profile_research as research;
}

pub mod prelude {
    pub use aidens_agency_kit::{
        AgencyPolicyEngineV1, AgencyPolicyInputV1, AgencyPolicyOutcomeV1, AgencyPolicyReportV1,
        InfluenceClassV1,
    };
    pub use aidens_app_kit::{AiDENsApp, AiDENsAppBuilder, AiDENsProfile};
    pub use aidens_contracts::{
        AiDENsAppPlanV1, AidensRunContextV1, CanonicalToolSideEffectClass, CompactionReportV1,
        CompiledRegionGraphV1, CompletionAuditReportV1, ConvergenceReportV1,
        CrossPassTraceabilityMatrixV1, ExampleAppManifestV1, HistoryPreservationReportV1,
        InstallSmokeReportV1, InvariantBudgetV1, KernelResidualReportV1, KernelRunDisplayReportV1,
        KernelSyndromeReportV1, KnownLimitationsRegisterV1, OperatorStatusReportV1,
        OracleSliceRequestV1, RegionContractV1, RegressionDebtLedgerV1, ReleaseArtifactManifestV1,
        ReleaseReadinessReportV1, RemovalFrontierV1, RiskDisclosureV1, RunReportV1,
        SubtractionPlanV1, SupportCoreV1, TurnFinalStateV1,
    };
    pub use aidens_kernel_kit::{
        CanonicalKernelAdapter, CompileOutput, CompilerPolicy, ExecutionReport, OracleAssessment,
    };
    pub use aidens_profile_coding::coding_agent_plan;
    pub use aidens_profile_daemon::autonomous_daemon_plan;
    pub use aidens_profile_desktop::desktop_assistant_plan;
    pub use aidens_profile_memory::memory_agent_plan;
    pub use aidens_profile_research::research_workbench_plan;
    pub use aidens_runner::{AiDENsRunInput, AiDENsRunOutput, AiDENsRunner};
}
