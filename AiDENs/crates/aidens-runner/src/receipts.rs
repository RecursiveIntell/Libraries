//! Receipt and output DTOs for runner material operations.
//!
//! These are AiDENs-local execution receipts; canonical receipt truth remains
//! with `aidens-receipts` and sibling verification crates.

use super::*;

#[derive(Debug, Clone)]
pub struct PlanReceiptV1 {
    pub receipt_id: ArtifactId,
    pub plan_id: ArtifactId,
    pub step: u32,
    pub action: String,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ToolRouteReceiptV1 {
    pub receipt_id: ArtifactId,
    pub plan_id: ArtifactId,
    pub step: u32,
    pub requested_tool_ids: Vec<String>,
    pub exposed_tool_ids: Vec<String>,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ToolCallReceiptV1 {
    pub receipt_id: ArtifactId,
    pub plan_id: ArtifactId,
    pub step: u32,
    pub run_id: String,
    pub permitted_tool_calls: usize,
    pub blocked_tool_calls: usize,
    pub succeeded_tool_calls: usize,
    pub failed_tool_calls: usize,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VerificationReceiptV1 {
    pub receipt_id: ArtifactId,
    pub step: u32,
    pub check: String,
    pub passed: bool,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AbstentionReceiptV1 {
    pub receipt_id: ArtifactId,
    pub step: u32,
    pub reason_code: String,
    pub blocked_action: String,
    pub evidence: Vec<String>,
    pub required_permits: Vec<String>,
    pub can_resume: bool,
    pub support_impact: String,
}

#[derive(Debug, Clone)]
pub struct RepairPlanDisplayReceiptV1 {
    pub repair_id: ArtifactId,
    pub source_run_id: Option<String>,
    pub failure_kind: String,
    pub candidate_repair_actions: Vec<String>,
    pub required_verification: Vec<String>,
    pub required_permits: Vec<String>,
    pub risk_level: String,
    pub canonical_owner: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FinalizationReceiptV1 {
    pub receipt_id: ArtifactId,
    pub step: u32,
    pub outcome: String,
    pub final_state: String,
    pub blocked: bool,
    pub support_label: String,
    pub reason_codes: Vec<String>,
}

/// Identity that scopes plan-act-verify receipts: the agent, the app, the
/// agent spec's content digest, and, once a turn has run, that turn's run ID.
/// Receipt IDs are derived from this scope plus the receipt's own fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentRecordScope {
    agent_id: String,
    app_id: String,
    spec_material: String,
    run_id: Option<String>,
}

impl AgentRecordScope {
    pub(crate) fn new(spec: &AgentSpecV1, app_id: &str) -> Self {
        Self {
            agent_id: spec.agent_id.clone(),
            app_id: app_id.to_string(),
            spec_material: RecordIdMaterial::new("agent-spec")
                .content(spec)
                .material()
                .to_string(),
            run_id: None,
        }
    }

    pub(crate) fn for_run(&self, run_id: &str) -> Self {
        Self {
            run_id: Some(run_id.to_string()),
            ..self.clone()
        }
    }

    fn material(&self, prefix: &str) -> RecordIdMaterial {
        RecordIdMaterial::new(prefix)
            .part(&self.agent_id)
            .part(&self.app_id)
            .part(&self.spec_material)
            .opt(self.run_id.as_deref())
    }
}

impl PlanReceiptV1 {
    /// Derive `plan_id` and `receipt_id` from the scope and plan content.
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        let material = scope
            .material("agent-plan")
            .part(self.step.to_string())
            .part(&self.action)
            .parts(&self.reason_codes);
        self.plan_id = material.clone().part("plan").id();
        self.receipt_id = material.part("receipt").id();
        self
    }
}

impl ToolRouteReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.receipt_id = scope
            .material("tool-route")
            .part(self.plan_id.as_str())
            .part(self.step.to_string())
            .parts(&self.requested_tool_ids)
            .parts(&self.exposed_tool_ids)
            .parts(&self.reason_codes)
            .id();
        self
    }
}

impl ToolCallReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.receipt_id = scope
            .material("agent-tool-call")
            .part(self.plan_id.as_str())
            .part(self.step.to_string())
            .part(&self.run_id)
            .part(self.permitted_tool_calls.to_string())
            .part(self.blocked_tool_calls.to_string())
            .part(self.succeeded_tool_calls.to_string())
            .part(self.failed_tool_calls.to_string())
            .parts(&self.reason_codes)
            .id();
        self
    }
}

impl VerificationReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.receipt_id = scope
            .material("agent-verification")
            .part(self.step.to_string())
            .part(&self.check)
            .debug(&self.passed)
            .parts(&self.reason_codes)
            .id();
        self
    }
}

impl AbstentionReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.receipt_id = scope
            .material("agent-abstention")
            .part(self.step.to_string())
            .part(&self.reason_code)
            .part(&self.blocked_action)
            .parts(&self.evidence)
            .parts(&self.required_permits)
            .debug(&self.can_resume)
            .part(&self.support_impact)
            .id();
        self
    }
}

impl RepairPlanDisplayReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.repair_id = scope
            .material("agent-repair")
            .opt(self.source_run_id.as_deref())
            .part(&self.failure_kind)
            .parts(&self.candidate_repair_actions)
            .parts(&self.required_verification)
            .parts(&self.required_permits)
            .part(&self.risk_level)
            .opt(self.canonical_owner.as_deref())
            .id();
        self
    }
}

impl FinalizationReceiptV1 {
    pub(crate) fn with_scoped_id(mut self, scope: &AgentRecordScope) -> Self {
        self.receipt_id = scope
            .material("agent-finalization")
            .part(self.step.to_string())
            .part(&self.outcome)
            .part(&self.final_state)
            .debug(&self.blocked)
            .part(&self.support_label)
            .parts(&self.reason_codes)
            .id();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanActVerifyOutcomeV1 {
    Success,
    Abstained,
    RepairNeeded,
    Failed,
}

#[derive(Debug, Clone)]
pub struct PlanActVerifyLoopV1Output {
    pub agent_id: String,
    pub app_id: String,
    pub profile: String,
    pub support_label: String,
    pub outcome: PlanActVerifyOutcomeV1,
    pub turns_used: u32,
    pub max_turns: u32,
    pub plan_receipts: Vec<PlanReceiptV1>,
    pub tool_route_receipts: Vec<ToolRouteReceiptV1>,
    pub tool_call_receipts: Vec<ToolCallReceiptV1>,
    pub verification_receipts: Vec<VerificationReceiptV1>,
    pub memory_grounding_receipts: Vec<String>,
    pub abstention_receipt: Option<AbstentionReceiptV1>,
    pub repair_plan: Option<RepairPlanDisplayReceiptV1>,
    pub finalization: Option<FinalizationReceiptV1>,
    pub run_output: Option<AiDENsRunOutput>,
}

impl PlanActVerifyLoopV1Output {
    pub(crate) fn abstention(
        agent: &AgentSpecV1,
        step: u32,
        reason_code: impl Into<String>,
    ) -> Self {
        let scope = AgentRecordScope::new(agent, "aidens-plan-act-verify-loop");
        Self {
            agent_id: agent.agent_id.clone(),
            app_id: "aidens-plan-act-verify-loop".into(),
            profile: agent.profile.clone(),
            support_label: agent.support_label.to_string(),
            outcome: PlanActVerifyOutcomeV1::Abstained,
            turns_used: 0,
            max_turns: agent.budget_policy.max_turns,
            plan_receipts: Vec::new(),
            tool_route_receipts: Vec::new(),
            tool_call_receipts: Vec::new(),
            verification_receipts: Vec::new(),
            memory_grounding_receipts: Vec::new(),
            abstention_receipt: Some(
                AbstentionReceiptV1 {
                    receipt_id: unset_record_id(),
                    step,
                    reason_code: reason_code.into(),
                    blocked_action: "execution-blocked-before-run".into(),
                    evidence: Vec::new(),
                    required_permits: Vec::new(),
                    can_resume: true,
                    support_impact: "partial".into(),
                }
                .with_scoped_id(&scope),
            ),
            repair_plan: None,
            finalization: None,
            run_output: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn assemble_v3_bundle(
        &self,
        run_id: impl Into<String>,
        profile: impl Into<String>,
        canonical_execution_context: aidens_contracts::canonical_stack::ForgeExecutionContextV1,
        event_log: AiDENsRunEventLogDigestV1,
        budget: AiDENsRunBudgetDeadlineV1,
        support: AiDENsRunSupportTierEvidenceV1,
        support_labels: Vec<String>,
        replay: AiDENsRunReplayNormalizationV1,
        failure: AiDENsRunFailureTaxonomyV1,
        attempt_family_id: ArtifactId,
        attempt_id: StackAttemptId,
        trial_id: StackTrialId,
        agent_spec_digest: DisplayDigestV1,
        memory_grounding_receipts: Vec<String>,
        outputs: Vec<String>,
        replay_instructions: Vec<String>,
        blocked_checks: Vec<String>,
    ) -> AiDENsRunBundleV3 {
        let mut bundle = AiDENsRunBundleV3::new(
            run_id,
            profile,
            canonical_execution_context,
            event_log,
            budget,
            support,
            support_labels,
            replay,
            failure,
            attempt_family_id,
            attempt_id,
            trial_id,
            agent_spec_digest,
        );
        bundle.provider_receipts = self
            .tool_route_receipts
            .iter()
            .map(|receipt| receipt.receipt_id.to_string())
            .collect();
        bundle.tool_receipts = self
            .tool_call_receipts
            .iter()
            .map(|receipt| receipt.receipt_id.to_string())
            .collect();
        bundle.permit_receipts = self
            .tool_call_receipts
            .iter()
            .map(|receipt| format!("permit-use:{}", receipt.receipt_id))
            .collect();
        bundle.memory_grounding_receipts = memory_grounding_receipts;
        bundle.verification_receipts = self
            .verification_receipts
            .iter()
            .map(|receipt| receipt.receipt_id.to_string())
            .collect();
        bundle.abstention_receipts = self
            .abstention_receipt
            .as_ref()
            .map(|receipt| vec![receipt.receipt_id.to_string()])
            .unwrap_or_default();
        bundle.repair_plan_receipts = self
            .repair_plan
            .as_ref()
            .map(|receipt| vec![receipt.repair_id.to_string()])
            .unwrap_or_default();
        bundle.outputs = outputs;
        bundle.replay_instructions = replay_instructions;
        bundle.blocked_checks = blocked_checks;
        bundle
    }
}
