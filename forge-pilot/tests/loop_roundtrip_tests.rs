mod common;

use common::{
    base_loop_config, import_v3_bundle, install_governance, install_permissive_governance,
    open_forge_store, open_memory_store, point_config_at_dir, resources, sample_bundle, tempdir,
    write_patch_fixture, write_source_file,
};
use forge_pilot::{
    canonical_roundtrip, observe_scope, score_targets, ActionFamily, LoopRunner, PilotError,
    PilotHistory,
};
use knowledge_runtime::Scope;

#[tokio::test]
async fn loop_runner_executes_oracle_and_patch_families_with_real_roundtrips() {
    let oracle_dir = tempdir();
    let oracle_memory = open_memory_store(oracle_dir.path());
    let oracle_forge = open_forge_store(oracle_dir.path());
    let oracle_scope = Scope::new("pilot-loop-oracle");
    let mut oracle_config = base_loop_config(oracle_scope.clone());
    point_config_at_dir(&mut oracle_config, oracle_dir.path());
    write_source_file(
        oracle_dir.path(),
        "src/lib.rs",
        "pub fn oracle_loop_fixture() -> bool { true }\n",
    );

    import_v3_bundle(
        &oracle_memory,
        &oracle_forge,
        &oracle_scope.namespace,
        &sample_bundle("loop-oracle"),
    )
    .await;
    install_permissive_governance(&oracle_memory).await;

    let oracle_resources = resources(oracle_memory, oracle_forge, &oracle_config);
    let mut oracle_runner = LoopRunner::new(oracle_config, oracle_resources);
    let oracle_report = oracle_runner.run().await.unwrap();
    assert!(oracle_report.imports_completed >= 1);
    assert_eq!(
        oracle_report.iterations[0].action_family,
        Some(ActionFamily::Oracle)
    );

    let patch_dir = tempdir();
    let patch_memory = open_memory_store(patch_dir.path());
    let patch_forge = open_forge_store(patch_dir.path());
    let patch_scope = Scope::new("pilot-loop-patch");
    let mut patch_config = base_loop_config(patch_scope.clone());
    point_config_at_dir(&mut patch_config, patch_dir.path());
    write_source_file(
        patch_dir.path(),
        "src/lib.rs",
        "pub fn patch_loop_fixture() -> bool { true }\n",
    );

    import_v3_bundle(
        &patch_memory,
        &patch_forge,
        &patch_scope.namespace,
        &sample_bundle("loop-patch"),
    )
    .await;
    install_permissive_governance(&patch_memory).await;

    let preview_resources = resources(patch_memory.clone(), patch_forge, &patch_config);
    let preview_observation = observe_scope(
        &preview_resources.runtime,
        &preview_resources.memory_store,
        &patch_config,
    )
    .await
    .unwrap();
    let preview_candidates = score_targets(
        &preview_observation,
        &PilotHistory::default(),
        &patch_config,
    );
    let seeded_target_key = preview_candidates.first().unwrap().stable_key.clone();
    let (fixture_path, patch) = write_patch_fixture(patch_dir.path());
    patch_config
        .patch_plan_seeds
        .push(forge_pilot::PatchPlanSeed {
            target_key: seeded_target_key,
            fixture_path: fixture_path.to_string_lossy().to_string(),
            patch,
            experiment_config: forge_engine::ExperimentConfig::default(),
            description: "patch fixture".into(),
        });

    let patch_forge = open_forge_store(&patch_dir.path().join("patch-loop-forge"));
    import_v3_bundle(
        &patch_memory,
        &patch_forge,
        &patch_scope.namespace,
        &sample_bundle("loop-patch-2"),
    )
    .await;
    let fixture_before = snapshot_tree(&fixture_path);
    let patch_resources = resources(patch_memory, patch_forge, &patch_config);
    let mut patch_runner = LoopRunner::new(patch_config, patch_resources);
    let patch_report = patch_runner.run().await.unwrap();
    // R03 default-deny: the paired-patch plan is selected, but the loop never
    // mints an in-process permit for it and never reaches `execute_plan`, so
    // no action runs, nothing is exported, and the fixture is untouched.
    let first = &patch_report.iterations[0];
    assert!(matches!(
        first.check_plan.as_ref().map(|plan| plan.method),
        Some(verification_control::CheckMethod::PairedPatch)
    ));
    assert_eq!(patch_report.actions_executed, 0);
    assert_ne!(first.action_family, Some(ActionFamily::PairedPatch));
    assert!(!first.export_completed);
    assert_eq!(
        first
            .verification_attempt
            .as_ref()
            .map(|attempt| attempt.state),
        Some(verification_control::VerificationAttemptState::Blocked)
    );
    assert_eq!(snapshot_tree(&fixture_path), fixture_before);
}

fn snapshot_tree(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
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

#[tokio::test]
async fn canonical_roundtrip_records_durable_failure_receipt_when_import_breaks() {
    let dir = tempdir();
    let memory_store = open_memory_store(dir.path());
    let forge_store = open_forge_store(dir.path());
    let scope = Scope::new("pilot-roundtrip-failure");

    let conn = rusqlite::Connection::open(dir.path().join("memory.db")).unwrap();
    conn.execute_batch("DROP TABLE claim_versions;").unwrap();

    let err = canonical_roundtrip(
        &sample_bundle("roundtrip-failure"),
        &scope.namespace,
        &forge_store,
        &memory_store,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, PilotError::Memory(_)));

    let failures = memory_store
        .query_projection_import_failures(Some(&scope.namespace), 8)
        .await
        .unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].scope_namespace, scope.namespace);
    assert_eq!(failures[0].source_authority, "forge");
    assert!(failures[0]
        .error_message
        .contains("no such table: claim_versions"));
}

#[tokio::test]
async fn observation_only_mode_never_executes_the_oracle_family() {
    // S3-01: the bounded read-only mode must make `execute_plan` unreachable.
    // This mirrors the executing oracle setup above; the ONLY difference is
    // `observation_only = true`, so the assertion is a real differential.
    let dir = tempdir();
    let memory = open_memory_store(dir.path());
    let forge = open_forge_store(dir.path());
    let scope = Scope::new("pilot-observation-only");
    let mut config = base_loop_config(scope.clone());
    point_config_at_dir(&mut config, dir.path());
    write_source_file(
        dir.path(),
        "src/lib.rs",
        "pub fn observation_only_fixture() -> bool { true }\n",
    );

    import_v3_bundle(
        &memory,
        &forge,
        &scope.namespace,
        &sample_bundle("observation-only"),
    )
    .await;
    install_permissive_governance(&memory).await;

    // The same setup that executes an Oracle action above, but read-only.
    config.observation_only = true;

    let resources = resources(memory, forge, &config);
    let mut runner = LoopRunner::new(config, resources);
    let report = runner.run().await.unwrap();

    assert_eq!(
        report.actions_executed, 0,
        "observation-only mode must never execute a plan"
    );
    for iteration in &report.iterations {
        assert_eq!(
            iteration.action_family, None,
            "no action family may be recorded in observation-only mode"
        );
    }
    assert!(
        report.receipt.non_authoritative,
        "pilot output remains non-authoritative"
    );
}

#[tokio::test]
async fn advisory_only_governance_observes_without_acting() {
    // The same setup executes an oracle action when governance allows it. Both of these ask for
    // observation only, so nothing may be executed, exported or imported.
    for (predicate, content) in [
        (
            forge_pilot::governance_predicates::CONSTITUTIONAL_AMENDMENT_PENDING,
            "true",
        ),
        (
            forge_pilot::governance_predicates::EFFECT_PREFLIGHT,
            "advisory_only",
        ),
    ] {
        let dir = tempdir();
        let memory = open_memory_store(dir.path());
        let forge = open_forge_store(dir.path());
        let scope = Scope::new("pilot-advisory-governance");
        let mut config = base_loop_config(scope.clone());
        point_config_at_dir(&mut config, dir.path());
        write_source_file(
            dir.path(),
            "src/lib.rs",
            "pub fn advisory_fixture() -> bool { true }\n",
        );
        import_v3_bundle(
            &memory,
            &forge,
            &scope.namespace,
            &sample_bundle("advisory"),
        )
        .await;
        install_governance(
            &memory,
            &[
                (
                    forge_pilot::governance_predicates::AUTHORITY_DELEGATION_VALID,
                    "true",
                ),
                (predicate, content),
            ],
        )
        .await;

        let resources = resources(memory, forge, &config);
        let mut runner = LoopRunner::new(config, resources);
        let report = runner.run().await.unwrap();

        assert_eq!(report.actions_executed, 0, "{predicate}");
        assert_eq!(report.exports_completed, 0, "{predicate}");
        assert_eq!(report.imports_completed, 0, "{predicate}");
        assert!(!report.iterations.is_empty(), "{predicate}");
        for iteration in &report.iterations {
            assert!(iteration.advisory_only, "{predicate}");
            assert_eq!(iteration.action_family, Some(ActionFamily::AdvisoryOnly));
        }
    }
}

#[tokio::test]
async fn observation_only_refuses_ambient_default_paths() {
    // S3-01.04: ambient default paths are forbidden in observation-only mode, so a
    // misconfigured read-only run fails loudly instead of opening a real store.
    let dir = tempdir();
    let memory = open_memory_store(dir.path());
    let forge = open_forge_store(dir.path());
    let scope = Scope::new("pilot-observation-only-paths");
    // base_loop_config leaves the ambient defaults (./memory, ./forge.db, .).
    let mut config = base_loop_config(scope);
    config.observation_only = true;

    let resources = resources(memory, forge, &config);
    let mut runner = LoopRunner::new(config, resources);
    let err = runner.run().await.unwrap_err();

    match err {
        PilotError::ObservationOnlyAmbientPath { field } => {
            assert!(
                matches!(
                    field.as_str(),
                    "memory_dir" | "forge_db_path" | "workspace_path"
                ),
                "unexpected field {field}"
            );
        }
        other => panic!("expected ObservationOnlyAmbientPath, got {other:?}"),
    }
}

#[tokio::test]
async fn observation_only_accepts_explicit_paths() {
    // Explicit paths satisfy the guard; execution stays unreachable.
    let dir = tempdir();
    let memory = open_memory_store(dir.path());
    let forge = open_forge_store(dir.path());
    let scope = Scope::new("pilot-observation-only-explicit");
    let mut config = base_loop_config(scope);
    point_config_at_dir(&mut config, dir.path());
    config.observation_only = true;

    let resources = resources(memory, forge, &config);
    let mut runner = LoopRunner::new(config, resources);
    let report = runner.run().await.unwrap();

    assert_eq!(report.actions_executed, 0);
}

#[tokio::test]
async fn observation_only_cannot_escape_into_execution_or_canonical_import() {
    // S3-01.06: even with PERMISSIVE governance installed and a target that WOULD
    // execute an action (the oracle setup above does), observation-only mode must
    // produce no action and no canonical import/export — nothing may escape into
    // patch execution or canonical import.
    let dir = tempdir();
    let memory = open_memory_store(dir.path());
    let forge = open_forge_store(dir.path());
    let scope = Scope::new("pilot-observation-only-escape");
    let mut config = base_loop_config(scope.clone());
    point_config_at_dir(&mut config, dir.path());
    write_source_file(
        dir.path(),
        "src/lib.rs",
        "pub fn escape_fixture() -> bool { true }\n",
    );

    import_v3_bundle(&memory, &forge, &scope.namespace, &sample_bundle("escape")).await;
    // Governance would otherwise allow the action (the oracle test relies on this).
    install_permissive_governance(&memory).await;
    config.observation_only = true;

    let resources = resources(memory, forge, &config);
    let mut runner = LoopRunner::new(config, resources);
    let report = runner.run().await.unwrap();

    assert_eq!(report.actions_executed, 0, "no action may execute");
    assert_eq!(report.exports_completed, 0, "no canonical export may occur");
    assert_eq!(report.imports_completed, 0, "no canonical import may occur");
    assert!(
        report.iterations.iter().all(|i| i.action_family.is_none()),
        "no iteration may record an action family"
    );
    assert!(
        report.receipt.non_authoritative,
        "pilot output remains non-authoritative"
    );
}
