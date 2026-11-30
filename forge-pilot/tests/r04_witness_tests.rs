//! R04 negative witnesses owned by forge-pilot: failed-import withholding and
//! the honesty of the convenience-score warning text in built bundles.
mod common;

use common::{
    base_loop_config, open_forge_store, open_memory_store, point_config_at_dir, resources,
    sample_bundle, tempdir, write_patch_fixture,
};
use forge_engine::{
    CargoAdapter, ExperimentConfig, ForgeConfig, HostBackend, PairedExperimentRunner,
};
use forge_pilot::act::{OracleExecution, PlanKind};
use forge_pilot::bundle_builder::{
    build_bundle_from_oracle, build_bundle_from_patch, OracleBundleInput, PatchBundleInput,
};
use forge_pilot::{canonical_roundtrip, observe_scope, PilotError};
use knowledge_runtime::Scope;

/// R04-N5: a failed import withholds everything downstream. No batch is
/// recorded as complete, so the memory store holds no completed import row
/// (the only rows `observe_scope` treats as an import), while the failure
/// itself is durably recorded.
#[tokio::test]
async fn failed_import_withholds_completed_import_and_downstream_state() {
    // Control: the same bundle through a healthy store completes and the pilot
    // observation sees it as a complete import.
    let healthy_dir = tempdir();
    let healthy_memory = open_memory_store(healthy_dir.path());
    let healthy_forge = open_forge_store(healthy_dir.path());
    let healthy_scope = Scope::new("r04-import-control");
    let mut healthy_config = base_loop_config(healthy_scope.clone());
    point_config_at_dir(&mut healthy_config, healthy_dir.path());
    let roundtrip = canonical_roundtrip(
        &sample_bundle("import-control"),
        &healthy_scope.namespace,
        &healthy_forge,
        &healthy_memory,
    )
    .await
    .unwrap();
    assert_eq!(roundtrip.import_result.status, "complete");
    let healthy_resources = resources(healthy_memory, healthy_forge, &healthy_config);
    let healthy_observation = observe_scope(
        &healthy_resources.runtime,
        &healthy_resources.memory_store,
        &healthy_config,
    )
    .await
    .unwrap();
    assert!(healthy_observation.import_log.is_some());
    assert!(healthy_observation.status.import_records_found);

    // Failure: the claim projection table is gone, so the import breaks.
    let dir = tempdir();
    let memory_store = open_memory_store(dir.path());
    let forge_store = open_forge_store(dir.path());
    let scope = Scope::new("r04-import-failure");
    let mut config = base_loop_config(scope.clone());
    point_config_at_dir(&mut config, dir.path());
    let conn = rusqlite::Connection::open(dir.path().join("memory.db")).unwrap();
    conn.execute_batch("DROP TABLE claim_versions;").unwrap();
    drop(conn);
    let error = canonical_roundtrip(
        &sample_bundle("import-failure"),
        &scope.namespace,
        &forge_store,
        &memory_store,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, PilotError::Memory(_)), "{error:?}");

    let imports = memory_store
        .query_projection_imports(Some(&scope.namespace), 10)
        .await
        .unwrap();
    assert!(
        imports.iter().all(|row| row.status != "complete"),
        "a failed import must not leave a complete import row: {imports:?}"
    );
    let failures = memory_store
        .query_projection_import_failures(Some(&scope.namespace), 10)
        .await
        .unwrap();
    assert_eq!(failures.len(), 1);
}

fn oracle_bundle() -> forge_engine::ExperimentEvidenceBundle {
    build_bundle_from_oracle(OracleBundleInput {
        plan: &PlanKind::OracleConservative,
        target_key: "r04-warning",
        trace_id: None,
        scope_namespace: "isolated",
        oracle_execution: &OracleExecution {
            assessment: None,
            delta_parity: None,
            temporal_replay: None,
            refutation: None,
        },
        known_threats: vec![],
    })
}

fn assert_scores_labelled_uncalibrated(bundle: &forge_engine::ExperimentEvidenceBundle) {
    assert_eq!(bundle.scores.weighted_total, 0.0);
    assert!(
        bundle.warnings.iter().any(|warning| {
            warning.contains("score fields unavailable")
                && warning.contains("not calibrated confidence")
                && warning.contains("independent acceptance")
        }),
        "convenience scores must be labelled unavailable/uncalibrated: {:?}",
        bundle.warnings
    );
    // The label must survive into the canonical contract consumers read.
    let canonical = bundle.to_canonical_evidence_bundle();
    let notes = canonical.verification_summary.unwrap().notes;
    assert!(
        notes
            .iter()
            .any(|note| note.contains("not calibrated confidence")),
        "{notes:?}"
    );
}

/// R04: bundle warnings label the numeric score fields as unavailable /
/// uncalibrated rather than as measured confidence, on both bundle builders,
/// and the label reaches the canonical verification notes.
#[tokio::test]
async fn bundle_warnings_label_convenience_scores_uncalibrated() {
    assert_scores_labelled_uncalibrated(&oracle_bundle());

    let dir = tempdir();
    let (fixture, patch) = write_patch_fixture(dir.path());
    let cfg = ForgeConfig {
        execution_backend_preference: "host".into(),
        ..Default::default()
    };
    let backend = HostBackend::new(&cfg);
    let experiment = ExperimentConfig::default();
    let result = PairedExperimentRunner::new(&backend, &CargoAdapter, &cfg)
        .run(&fixture, &patch, &experiment)
        .await
        .unwrap();
    let plan = PlanKind::PairedPatch {
        fixture_path: fixture.to_string_lossy().into(),
        patch,
        experiment_config: experiment,
        description: "test only".into(),
    };
    let bundle = build_bundle_from_patch(PatchBundleInput {
        plan: &plan,
        target_key: "r04-warning",
        trace_id: None,
        scope_namespace: "isolated",
        experiment_result: &result,
        known_threats: vec![],
    });
    assert_scores_labelled_uncalibrated(&bundle);
}
