//! R03 Phase C1: a static `ApprovalRecord` never satisfies `HumanReview` for a
//! paired-patch plan. Paired-patch human review is owned by the native Forge
//! approval lane (signed witness + durable one-shot permit), not by config.
use stack_ids::{AttemptId, ScopeKey, TraceCtx};
use verification_control::{
    CaseRegion, CheckMethod, CheckPlan, PromotionClass, ReversibilityClass, VerificationCase,
    VerificationCaseClass,
};
use verification_policy::{
    approval_matches, evaluate_policy, ApprovalRecord, ApprovalRequirement, ApprovalScope,
    AutonomyCeiling, MethodPolicy, PermitIssuanceError, PolicySnapshot,
};

const OPENED_AT: &str = "2026-11-28T08:30:00Z";

fn case_and_plan(method: CheckMethod) -> (VerificationCase, CheckPlan) {
    let case = VerificationCase::new(
        VerificationCaseClass::ThinExport,
        CaseRegion {
            namespace: "isolated".into(),
            scope_key: Some(ScopeKey::namespace_only("isolated")),
            target_key: "candidate".into(),
            region_id: None,
            region_digest_id: None,
            claim_version_id: None,
            as_of_recorded_at: None,
        },
        TraceCtx::generate(),
        AttemptId::new("paired-patch-human-review"),
        OPENED_AT,
        false,
        false,
    );
    let plan = CheckPlan::new(
        case.case_id.clone(),
        method,
        vec!["test".into()],
        PromotionClass::P2,
        ReversibilityClass::RequiresSupersession,
        true,
        false,
        false,
        "paired-patch human review",
        serde_json::json!({"patch": "fixed"}),
    );
    (case, plan)
}

fn policy_requiring_review(method: CheckMethod) -> PolicySnapshot {
    let mut policy = PolicySnapshot::permissive("explicit-policy", "2026-11-01T00:00:00Z");
    policy.autonomy_ceiling = AutonomyCeiling::PromotionEligible;
    policy.method_rules = vec![MethodPolicy {
        method,
        allowed: true,
        max_autonomy: AutonomyCeiling::PromotionEligible,
        approval_requirement: ApprovalRequirement::HumanReview,
    }];
    policy
}

fn exact_record(case: &VerificationCase, plan: &CheckPlan) -> ApprovalRecord {
    ApprovalRecord::new(
        "explicit-policy",
        Some(case.case_id.clone()),
        Some(plan.plan_id.clone()),
        ApprovalScope {
            namespace: "isolated".into(),
            target_key: Some("candidate".into()),
            method: Some(plan.method),
            promotion_class: Some(plan.promotion_class),
            expires_at: Some("2026-11-28T09:00:00Z".into()),
            reusable: false,
        },
        "operator",
        "2026-11-28T08:00:00Z",
        vec!["review:fixed".into()],
        "scoped approval",
    )
}

#[test]
fn static_record_never_satisfies_human_review_for_paired_patch() {
    let (case, plan) = case_and_plan(CheckMethod::PairedPatch);
    let policy = policy_requiring_review(CheckMethod::PairedPatch);
    let record = exact_record(&case, &plan);
    // Precondition: the record is otherwise an exact match, so the refusal
    // below is attributable to the paired-patch rule and nothing else.
    assert!(approval_matches(&record, &case, &plan, OPENED_AT));

    let decision = evaluate_policy(
        &policy,
        &case,
        &plan,
        std::slice::from_ref(&record),
        false,
        false,
    );
    assert!(decision.approval_required);
    assert!(!decision.approval_satisfied);
    assert!(decision
        .reasons
        .iter()
        .any(|reason| reason.contains("native Forge approval lane")));
    assert_eq!(
        decision.issue_execution_permit(&case, &plan, &[record]),
        Err(PermitIssuanceError::ApprovalRequired)
    );
}

#[test]
fn static_record_still_satisfies_human_review_for_oracle_methods() {
    let (case, plan) = case_and_plan(CheckMethod::ExactBoundedOracle);
    let policy = policy_requiring_review(CheckMethod::ExactBoundedOracle);
    let record = exact_record(&case, &plan);
    let decision = evaluate_policy(
        &policy,
        &case,
        &plan,
        std::slice::from_ref(&record),
        false,
        false,
    );
    assert!(decision.approval_required);
    assert!(decision.approval_satisfied);
}
