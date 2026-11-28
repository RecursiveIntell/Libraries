mod common;

use common::{
    base_loop_config, import_v3_bundle, open_forge_store, open_memory_store, resources,
    sample_bundle, tempdir, write_patch_fixture,
};
use forge_pilot::{
    canonical_roundtrip, execute_plan, observe_scope, score_targets, ActionFamily, PilotHistory,
};
use knowledge_runtime::Scope;
use verification_control::{
    CaseRegion, CheckMethod, CheckPlan, PromotionClass, ReversibilityClass, VerificationCase,
    VerificationCaseClass,
};
use verification_policy::{evaluate_policy, PolicySnapshot};

fn method_for_plan(plan: &forge_pilot::PlanKind) -> CheckMethod {
    match plan {
        forge_pilot::PlanKind::OracleExactBounded { .. } => CheckMethod::ExactBoundedOracle,
        forge_pilot::PlanKind::OracleConservative => CheckMethod::ConservativeOracle,
        forge_pilot::PlanKind::OracleDeltaParity { .. } => CheckMethod::DeltaParityOracle,
        forge_pilot::PlanKind::OracleTemporalReplay { .. } => CheckMethod::TemporalReplayOracle,
        forge_pilot::PlanKind::OracleCausalRefuter { .. } => CheckMethod::CausalRefuter,
        forge_pilot::PlanKind::OracleMinimalPerturbation { .. } => {
            CheckMethod::MinimalPerturbationOracle
        }
        forge_pilot::PlanKind::PairedPatch { .. } => CheckMethod::PairedPatch,
        forge_pilot::PlanKind::AdvisoryOnlyVerificationPlan(_) => CheckMethod::AdvisoryOnly,
    }
}

#[tokio::test]
async fn oracle_plan_executes_and_roundtrips_through_canonical_v3_lane() {
    let dir = tempdir();
    let memory_store = open_memory_store(dir.path());
    let forge_store = open_forge_store(dir.path());
    let scope = Scope::new("pilot-oracle");
    let config = base_loop_config(scope.clone());

    import_v3_bundle(
        &memory_store,
        &forge_store,
        &scope.namespace,
        &sample_bundle("oracle-1"),
    )
    .await;

    let resources = resources(memory_store, forge_store, &config);
    let observation = observe_scope(&resources.runtime, &resources.memory_store, &config)
        .await
        .unwrap();
    let candidates = score_targets(&observation, &PilotHistory::default(), &config);
    let candidate = candidates
        .into_iter()
        .find(|candidate| !matches!(candidate.plan, forge_pilot::PlanKind::PairedPatch { .. }))
        .unwrap();
    let verification_case = VerificationCase::new(
        VerificationCaseClass::ThinExport,
        CaseRegion {
            namespace: scope.namespace.clone(),
            scope_key: Some(config.scope.key()),
            target_key: candidate.stable_key.clone(),
            region_id: None,
            region_digest_id: None,
            claim_version_id: candidate.target.primary_claim_version_id(),
            as_of_recorded_at: None,
        },
        stack_ids::TraceCtx::generate(),
        stack_ids::AttemptId::generate(),
        "2026-03-24T00:00:00Z",
        false,
        false,
    );
    let check_plan = CheckPlan::new(
        verification_case.case_id.clone(),
        method_for_plan(&candidate.plan),
        candidate.plan.check_names(),
        PromotionClass::P2,
        ReversibilityClass::ReversibleScoped,
        true,
        false,
        false,
        "oracle plan test",
        candidate
            .plan
            .execution_input(&config.forge_config, &observation)
            .unwrap(),
    );
    let policy_snapshot = PolicySnapshot::permissive("oracle-plan-test", "2026-03-24T00:00:00Z");
    let policy_decision = evaluate_policy(
        &policy_snapshot,
        &verification_case,
        &check_plan,
        &[],
        false,
        false,
    );
    let permit = policy_decision
        .issue_execution_permit(&verification_case, &check_plan, &[])
        .unwrap();

    // A permit for this action must not authorize substituted observed inputs,
    // even if the namespace and selected target string are unchanged.
    let mut substituted = observation.clone();
    substituted.compiled = None;
    let substitution = execute_plan(
        &substituted,
        &candidate.stable_key,
        &candidate.plan,
        &permit,
        &config,
    )
    .await;
    assert!(
        matches!(
            substitution,
            Err(forge_pilot::PilotError::ExecutionBindingMismatch)
        ),
        "observation substitution reached action execution: {substitution:?}"
    );

    let action = execute_plan(
        &observation,
        &candidate.stable_key,
        &candidate.plan,
        &permit,
        &config,
    )
    .await
    .unwrap();
    assert_eq!(action.family, ActionFamily::Oracle);

    let roundtrip = canonical_roundtrip(
        action.bundle.as_ref().unwrap(),
        &scope.namespace,
        &resources.forge_store,
        &resources.memory_store,
    )
    .await
    .unwrap();

    assert_eq!(roundtrip.import_result.status, "complete");
}

#[tokio::test]
async fn exact_oracle_slice_must_match_the_owner_selected_slice() {
    let dir = tempdir();
    let memory_store = open_memory_store(dir.path());
    let forge_store = open_forge_store(dir.path());
    let scope = Scope::new("pilot-slice-binding");
    let config = base_loop_config(scope.clone());
    import_v3_bundle(
        &memory_store,
        &forge_store,
        &scope.namespace,
        &sample_bundle("slice-binding"),
    )
    .await;
    let resources = resources(memory_store, forge_store, &config);
    let observation = observe_scope(&resources.runtime, &resources.memory_store, &config)
        .await
        .unwrap();
    let selected_id = observation
        .compiled
        .as_ref()
        .unwrap()
        .oracle_candidates
        .first()
        .unwrap()
        .oracle_slice_id
        .clone();

    for mode in ["matching", "wrong", "absent"] {
        let mut input = observation.clone();
        if mode == "absent" {
            input.compiled.as_mut().unwrap().oracle_candidates.clear();
        }
        let requested = if mode == "wrong" {
            stack_ids::OracleSliceId::new("oracle:not-the-owner-selected-slice")
        } else {
            selected_id.clone()
        };
        let plan = forge_pilot::PlanKind::OracleExactBounded {
            oracle_slice_id: requested.clone(),
        };
        let case = VerificationCase::new(
            VerificationCaseClass::ThinExport,
            CaseRegion {
                namespace: scope.namespace.clone(),
                scope_key: Some(config.scope.key()),
                target_key: "slice-binding".into(),
                region_id: None,
                region_digest_id: None,
                claim_version_id: None,
                as_of_recorded_at: None,
            },
            stack_ids::TraceCtx::generate(),
            stack_ids::AttemptId::generate(),
            "2026-03-24T00:00:00Z",
            false,
            false,
        );
        let check = CheckPlan::new(
            case.case_id.clone(),
            CheckMethod::ExactBoundedOracle,
            plan.check_names(),
            PromotionClass::P2,
            ReversibilityClass::ReversibleScoped,
            true,
            false,
            false,
            "exact slice binding witness",
            plan.execution_input(&config.forge_config, &input).unwrap(),
        );
        let policy = PolicySnapshot::permissive("slice-binding-test", "2026-03-24T00:00:00Z");
        let decision = evaluate_policy(&policy, &case, &check, &[], false, false);
        let permit = decision.issue_execution_permit(&case, &check, &[]).unwrap();
        let result = execute_plan(&input, "slice-binding", &plan, &permit, &config).await;
        if mode == "matching" {
            let action = result.unwrap();
            assert_eq!(
                action
                    .oracle_execution
                    .unwrap()
                    .assessment
                    .unwrap()
                    .slice_id,
                requested
            );
        } else {
            assert!(matches!(result, Err(forge_pilot::PilotError::ExecutionBindingMismatch)),
                "{mode} slice must refuse rather than evaluate or bundle another/no slice: {result:?}");
        }
    }
}

/// R03 C2: even with a valid in-process permit, `execute_plan` refuses a
/// paired-patch plan with a typed error *before backend selection*. The forge
/// config below makes `select_backend` fail deterministically
/// (`sealed_local` + `host` without `sealed_allow_host_backend` ->
/// `SealedModeUnsupported`), so getting `PairedPatchRequiresForgeExecutor`
/// instead of a forge/backend error proves the refusal precedes selection.
/// (The fixture-tree equality at the end is only a sanity check: any backend
/// works on a temp copy, so it cannot by itself prove nothing ran.)
#[tokio::test]
async fn execute_plan_refuses_paired_patch_even_with_a_valid_permit() {
    let dir = tempdir();
    let memory_store = open_memory_store(dir.path());
    let forge_store = open_forge_store(dir.path());
    let scope = Scope::new("pilot-paired-patch-refusal");
    let mut config = base_loop_config(scope.clone());
    config.forge_config.mode = "sealed_local".into();
    config.forge_config.execution_backend_preference = "host".into();
    assert!(!config.forge_config.sealed_allow_host_backend);
    assert!(
        forge_engine::select_backend(&config.forge_config).is_err(),
        "precondition: backend selection must fail for this config"
    );
    import_v3_bundle(
        &memory_store,
        &forge_store,
        &scope.namespace,
        &sample_bundle("paired-patch-refusal"),
    )
    .await;
    let resources = resources(memory_store, forge_store, &config);
    let observation = observe_scope(&resources.runtime, &resources.memory_store, &config)
        .await
        .unwrap();
    let (fixture_path, patch) = write_patch_fixture(dir.path());
    let before = read_tree(&fixture_path);
    let plan = forge_pilot::PlanKind::PairedPatch {
        fixture_path: fixture_path.display().to_string(),
        patch,
        experiment_config: forge_engine::ExperimentConfig::default(),
        description: "refused".into(),
    };
    let case = VerificationCase::new(
        VerificationCaseClass::ThinExport,
        CaseRegion {
            namespace: scope.namespace.clone(),
            scope_key: Some(config.scope.key()),
            target_key: "paired-patch-refusal".into(),
            region_id: None,
            region_digest_id: None,
            claim_version_id: None,
            as_of_recorded_at: None,
        },
        stack_ids::TraceCtx::generate(),
        stack_ids::AttemptId::generate(),
        "2026-03-24T00:00:00Z",
        false,
        false,
    );
    let check = CheckPlan::new(
        case.case_id.clone(),
        CheckMethod::PairedPatch,
        plan.check_names(),
        PromotionClass::P2,
        ReversibilityClass::ReversibleScoped,
        true,
        false,
        false,
        "paired-patch refusal witness",
        plan.execution_input(&config.forge_config, &observation)
            .unwrap(),
    );
    // Permissive policy has no HumanReview rule, so a permit really issues;
    // the refusal below is therefore owned by `execute_plan` itself.
    let policy = PolicySnapshot::permissive("paired-patch-refusal", "2026-03-24T00:00:00Z");
    let decision = evaluate_policy(&policy, &case, &check, &[], false, false);
    let permit = decision.issue_execution_permit(&case, &check, &[]).unwrap();
    let result = execute_plan(
        &observation,
        "paired-patch-refusal",
        &plan,
        &permit,
        &config,
    )
    .await;
    assert!(
        matches!(
            result,
            Err(forge_pilot::PilotError::PairedPatchRequiresForgeExecutor)
        ),
        "paired patch must be refused: {result:?}"
    );
    assert_eq!(read_tree(&fixture_path), before);
}

fn read_tree(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}
