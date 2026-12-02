#![allow(clippy::expect_used)]

//! R04 negative witnesses owned by forge-engine: promotion gates, canonical
//! evidence-bundle lifecycle derivation, envelope tamper refusal and the
//! "import never grants rollout" boundary.
//!
//! Every test drives the real owner API (`promote`, `ExperimentEvidenceBundle::
//! to_canonical_evidence_bundle`, `export_bundle`, `transform_envelope_v3`).
//! Tests that include a positive control prove the negative outcome is caused
//! by the condition under test rather than by an unrelated refusal.

use forge_engine::config::ForgeConfig;
use forge_engine::lab::emitters::AlgebraSpec;
use forge_engine::lab::evidence::{
    AssessmentCategory, BaselineOrPatch, ContradictionState, EvidenceAssessment, PairComparability,
    SampleSupport, VerificationTrial,
};
use forge_engine::lab::promote::{promote, BasisVersion};
use forge_engine::{ExperimentEvidenceBundle, ForgeError, ForgeResult, ForgeStore, ScoreVector};
use forge_memory_bridge::transform_envelope_v3;
use semantic_memory_forge::{PromotionState, VerificationLifecycleState};
use stack_ids::{AttemptId, TrialId};
use tempfile::TempDir;

// ── promotion fixtures (same shape as promotion_tests.rs) ──

fn open_test_store() -> (TempDir, ForgeStore) {
    let dir = TempDir::new().unwrap();
    let store = ForgeStore::open(&dir.path().join("forge.db")).unwrap();
    (dir, store)
}

fn insert_candidate(store: &ForgeStore, candidate_id: &str) {
    let spec = serde_json::to_string(&AlgebraSpec::default()).unwrap();
    store
        .insert_candidate(candidate_id, &spec, "[]", "active")
        .unwrap();
}

fn insert_eval_run(store: &ForgeStore, candidate_id: &str, eval_id: &str, weighted_total: f64) {
    let scores = ScoreVector {
        correctness: 1.0,
        novelty: 0.1,
        stability: 0.0,
        weighted_total,
        cea_confidence: None,
        cea_predicted_correctness: None,
    };
    store
        .insert_eval_run(
            eval_id,
            candidate_id,
            "task-1",
            "host",
            0,
            &format!("mindstate:{eval_id}"),
            &format!("patch:{eval_id}"),
            &format!("sig:{eval_id}"),
            &serde_json::to_string(&scores).unwrap(),
            "[]",
            "inline:test",
            None,
        )
        .unwrap();
    // Explicit synthetic default-control evaluations for bootstrap witnesses.
    if candidate_id != "baseline" && store.count_promotions().unwrap() == 0 {
        let baseline_id = "forge-default-baseline";
        if store.get_candidate_spec(baseline_id).is_err() {
            insert_candidate(store, baseline_id);
        }
        let baseline_scores = ScoreVector {
            correctness: 0.0,
            weighted_total: 0.0,
            ..scores
        };
        store
            .insert_eval_run(
                &format!("default-control:{eval_id}"),
                baseline_id,
                "task-1",
                "host",
                0,
                "default-mindstate",
                "default-patch",
                "default-structure",
                &serde_json::to_string(&baseline_scores).unwrap(),
                "[]",
                "inline:test",
                None,
            )
            .unwrap();
    }
}

fn clean_assessment() -> EvidenceAssessment {
    EvidenceAssessment {
        reproducibility: AssessmentCategory::Strong,
        isolation: AssessmentCategory::Strong,
        contradiction_state: ContradictionState::Clean,
        sample_support: SampleSupport::Sufficient,
    }
}

fn insert_assessment(
    store: &ForgeStore,
    candidate_id: &str,
    bundle_id: &str,
    assessment: &EvidenceAssessment,
) {
    store
        .insert_evidence_bundle(
            bundle_id,
            candidate_id,
            &format!("eval:{bundle_id}"),
            "v0001",
            &format!("trace:{bundle_id}"),
            "{}",
            "[]",
            None,
            None,
            Some(&serde_json::to_string(assessment).unwrap()),
            "[]",
        )
        .unwrap();
    back_assessment_with_executions(store, bundle_id, assessment);
}

/// Replace the stored canonical bundle with one whose retained executions back
/// the assessment: two completed distinct trials and a valid comparability
/// verdict. Promotion refuses assessments with no such executions (R04), so
/// positive-path fixtures must carry them. `created_at` is left untouched.
fn back_assessment_with_executions(
    store: &ForgeStore,
    bundle_id: &str,
    assessment: &EvidenceAssessment,
) {
    let mut bundle: forge_engine::ExperimentEvidenceBundle =
        serde_json::from_value(serde_json::json!({
            "bundle_id": bundle_id,
            "candidate_id": "unused",
            "eval_id": format!("eval:{bundle_id}"),
            "version_id": "v0001",
            "scores": {
                "correctness": 0.0, "novelty": 0.0, "stability": 0.0,
                "weighted_total": 0.0, "cea_confidence": null,
                "cea_predicted_correctness": null
            },
            "hypotheses": [],
            "verification": null,
            "trace_id": null
        }))
        .unwrap();
    bundle.assessment = Some(assessment.clone());
    bundle.pair_comparability = Some(forge_engine::lab::evidence::PairComparability {
        valid: true,
        violations: vec![],
    });
    bundle.verification_trials = [
        (
            "trial-b",
            forge_engine::lab::evidence::BaselineOrPatch::Baseline,
        ),
        (
            "trial-p",
            forge_engine::lab::evidence::BaselineOrPatch::Patched,
        ),
    ]
    .into_iter()
    .map(
        |(id, side)| forge_engine::lab::evidence::VerificationTrial {
            trial_id: stack_ids::TrialId::new(id),
            attempt_id: stack_ids::AttemptId::new("attempt-fixture"),
            baseline_or_patch: side,
            completed: true,
            receipts: vec![],
        },
    )
    .collect();
    let canonical = serde_json::to_string(&bundle.to_canonical_evidence_bundle()).unwrap();
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "UPDATE evidence_bundles SET canonical_bundle_json = ?1 WHERE bundle_id = ?2",
        rusqlite::params![canonical, bundle_id],
    )
    .unwrap();
}

/// A store whose latest promotion is a baseline averaging 0.30, plus a second
/// candidate with two eval runs averaging `candidate_weighted` and a clean
/// verification assessment. Only the weighted score differs between cases.
fn store_with_baseline_and_candidate(candidate_weighted: f64) -> (TempDir, ForgeStore) {
    let (dir, store) = open_test_store();
    insert_candidate(&store, "baseline");
    insert_eval_run(&store, "baseline", "eval-base-1", 0.30);
    insert_eval_run(&store, "baseline", "eval-base-2", 0.30);
    store
        .insert_promotion(
            "v0001",
            "baseline",
            &serde_json::to_string(&AlgebraSpec::default()).unwrap(),
            "{}",
            "{}",
            "baseline-checksum",
            None,
        )
        .unwrap();
    insert_candidate(&store, "cand");
    insert_eval_run(&store, "cand", "eval-cand-1", candidate_weighted);
    insert_eval_run(&store, "cand", "eval-cand-2", candidate_weighted);
    insert_assessment(&store, "cand", "bundle-cand", &clean_assessment());
    (dir, store)
}

fn candidate_status(store: &ForgeStore, candidate_id: &str) -> String {
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.query_row(
        "SELECT status FROM candidates WHERE candidate_id = ?1",
        [candidate_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn assert_refused_on_weighted_improvement(store: &ForgeStore, result: ForgeResult<BasisVersion>) {
    match result {
        Err(ForgeError::PromotionFailed { criterion, .. }) => {
            assert_eq!(criterion, "weighted_improvement");
        }
        other => panic!("expected weighted_improvement refusal, got {other:?}"),
    }
    assert_eq!(
        store.count_promotions().unwrap(),
        1,
        "a refused candidate must not append a promotion"
    );
    assert_eq!(candidate_status(store, "cand"), "active");
}

/// R04-N1: an exact tie with the promoted baseline is not an improvement.
#[test]
fn exact_tie_with_baseline_is_not_promotion_eligible() {
    // Control: a clear improvement over the same baseline is promoted, so the
    // refusal below is caused by the tie and nothing else in the fixture.
    let (_control_dir, control_store) = store_with_baseline_and_candidate(0.40);
    let promoted = promote(&control_store, "cand", &ForgeConfig::default()).unwrap();
    assert_eq!(promoted.version_id, "v0002");

    let (_dir, store) = store_with_baseline_and_candidate(0.30);
    let result = promote(&store, "cand", &ForgeConfig::default());
    assert_refused_on_weighted_improvement(&store, result);
}

/// R04-N3: a candidate scoring below the promoted baseline is rejected.
#[test]
fn regressing_candidate_is_rejected_by_promotion() {
    let (_control_dir, control_store) = store_with_baseline_and_candidate(0.40);
    promote(&control_store, "cand", &ForgeConfig::default()).unwrap();

    let (_dir, store) = store_with_baseline_and_candidate(0.20);
    let result = promote(&store, "cand", &ForgeConfig::default());
    assert_refused_on_weighted_improvement(&store, result);
}

/// R04-N8 (superseded evidence): a newer evidence bundle supersedes an older
/// clean one for the same candidate; the stale clean bundle cannot be used to
/// promote once the latest bundle carries contradictions.
#[test]
fn superseded_clean_evidence_cannot_promote_after_newer_contradiction() {
    let (_control_dir, control_store) = open_test_store();
    insert_candidate(&control_store, "cand");
    insert_eval_run(&control_store, "cand", "eval-1", 0.30);
    insert_assessment(&control_store, "cand", "bundle-old", &clean_assessment());
    promote(&control_store, "cand", &ForgeConfig::default()).unwrap();

    let (_dir, store) = open_test_store();
    insert_candidate(&store, "cand");
    insert_eval_run(&store, "cand", "eval-1", 0.30);
    insert_assessment(&store, "cand", "bundle-old", &clean_assessment());
    // created_at is the insertion instant; keep the two strictly ordered.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut contradicted = clean_assessment();
    contradicted.contradiction_state = ContradictionState::HasContradictions;
    insert_assessment(&store, "cand", "bundle-new", &contradicted);

    match promote(&store, "cand", &ForgeConfig::default()) {
        Err(ForgeError::PromotionFailed { criterion, .. }) => {
            assert_eq!(criterion, "contradiction_state");
        }
        other => panic!("stale clean bundle must not promote, got {other:?}"),
    }
    assert_eq!(store.count_promotions().unwrap(), 0);
    assert_eq!(candidate_status(&store, "cand"), "active");
}

// ── canonical bundle lifecycle derivation ──

fn bundle_base() -> ExperimentEvidenceBundle {
    serde_json::from_value(serde_json::json!({
        "bundle_id": "r04-witness",
        "candidate_id": "candidate:r04-witness",
        "eval_id": "eval:r04-witness",
        "version_id": "v0001",
        "scores": {
            "correctness": 0.0, "novelty": 0.0, "stability": 0.0,
            "weighted_total": 0.0, "cea_confidence": null,
            "cea_predicted_correctness": null
        },
        "hypotheses": [],
        "verification": null,
        "trace_id": null
    }))
    .unwrap()
}

fn trial(id: &str, side: BaselineOrPatch, completed: bool) -> VerificationTrial {
    VerificationTrial {
        trial_id: TrialId::new(id),
        attempt_id: AttemptId::new("attempt-r04"),
        baseline_or_patch: side,
        completed,
        receipts: vec![],
    }
}

fn verifiable_bundle(completed: bool, comparable: bool) -> ExperimentEvidenceBundle {
    let mut bundle = bundle_base();
    bundle.assessment = Some(clean_assessment());
    bundle.pair_comparability = Some(PairComparability {
        valid: comparable,
        violations: if comparable {
            vec![]
        } else {
            vec!["baseline environment/provenance fingerprint drift".into()]
        },
    });
    bundle.verification_trials = vec![
        trial("trial-b", BaselineOrPatch::Baseline, completed),
        trial("trial-p", BaselineOrPatch::Patched, completed),
    ];
    bundle
}

fn lifecycle(bundle: &ExperimentEvidenceBundle) -> (VerificationLifecycleState, u32) {
    let canonical = bundle.to_canonical_evidence_bundle();
    let summary = canonical.verification_summary.expect("summary");
    (summary.lifecycle_state, summary.completed_trial_count)
}

/// R04-N2: trials present but none completed -> not verified.
#[test]
fn trials_present_but_none_completed_is_not_verified() {
    assert_eq!(
        lifecycle(&verifiable_bundle(true, true)),
        (VerificationLifecycleState::Verified, 2),
        "control: completed + comparable + strong assessment is verified"
    );
    let bundle = verifiable_bundle(false, true);
    assert_eq!(bundle.verification_trials.len(), 2);
    assert_eq!(
        lifecycle(&bundle),
        (VerificationLifecycleState::Unverified, 0)
    );
    assert_eq!(bundle.to_canonical_evidence_bundle().trial_count, 0);
}

/// R04-N7: invalid pair comparability -> lifecycle not verified.
#[test]
fn invalid_pair_comparability_is_not_verified() {
    assert_eq!(
        lifecycle(&verifiable_bundle(true, true)).0,
        VerificationLifecycleState::Verified,
        "control: the same bundle with valid comparability is verified"
    );
    let bundle = verifiable_bundle(true, false);
    let canonical = bundle.to_canonical_evidence_bundle();
    let summary = canonical.verification_summary.expect("summary");
    assert_eq!(summary.completed_trial_count, 2);
    assert_eq!(
        summary.lifecycle_state,
        VerificationLifecycleState::Unverified
    );
}

// ── envelope tamper refusal (import boundary) ──

fn envelope_bundle() -> ExperimentEvidenceBundle {
    let mut bundle = verifiable_bundle(true, true);
    bundle.created_at = "2026-03-07T00:00:00Z".into();
    bundle.hypotheses = vec![];
    bundle
}

/// R04-N4: a canonical evidence bundle altered after export is refused at
/// import (the envelope digest covers the canonical bundle).
#[tokio::test]
async fn tampered_canonical_evidence_bundle_is_refused_at_import() {
    let dir = TempDir::new().unwrap();
    let store = ForgeStore::open(&dir.path().join("forge.db")).unwrap();
    let envelope = forge_engine::export_bundle(&envelope_bundle(), "r04-tamper", &store)
        .await
        .unwrap();
    transform_envelope_v3(&envelope).expect("control: untampered envelope transforms");

    // Elevation attack: upgrade the exported promotion verdict.
    let mut elevated = envelope.clone();
    let canonical = elevated.evidence_bundle.as_mut().expect("canonical bundle");
    canonical
        .verification_summary
        .as_mut()
        .expect("summary")
        .promotion_state = PromotionState::Promoted {
        version_id: Some("forged".into()),
        promoted_at: None,
    };
    let error = transform_envelope_v3(&elevated).expect_err("tampered promotion state");
    assert!(
        error.to_string().to_lowercase().contains("digest"),
        "refusal must be a digest failure: {error}"
    );

    // Score inflation inside the canonical bundle is refused the same way.
    let mut inflated = envelope.clone();
    inflated.evidence_bundle.as_mut().expect("bundle").estimate = 0.99;
    let error = transform_envelope_v3(&inflated).expect_err("tampered estimate");
    assert!(
        error.to_string().to_lowercase().contains("digest"),
        "{error}"
    );
}

/// R04: evidence import never grants rollout (or rollback) decisions, even
/// for a bundle that is already promoted and fully verified.
#[tokio::test]
async fn evidence_export_and_transform_never_carry_rollout_decisions() {
    let dir = TempDir::new().unwrap();
    let store = ForgeStore::open(&dir.path().join("forge.db")).unwrap();
    let mut bundle = envelope_bundle();
    bundle.promotion_state = Some(PromotionState::Promoted {
        version_id: Some("version:r04".into()),
        promoted_at: Some("2026-03-11T00:00:00Z".into()),
    });
    let envelope = forge_engine::export_bundle(&bundle, "r04-rollout", &store)
        .await
        .unwrap();
    assert_eq!(
        envelope
            .evidence_bundle
            .as_ref()
            .and_then(|canonical| canonical.verification_summary.as_ref())
            .map(|summary| summary.promotion_state.clone()),
        Some(PromotionState::Promoted {
            version_id: Some("version:r04".into()),
            promoted_at: Some("2026-03-11T00:00:00Z".into()),
        }),
        "control: the exported bundle really is promoted"
    );
    assert!(envelope.rollout_decisions_v14.is_empty());
    assert!(envelope.rollback_decisions_v14.is_empty());
    let batch = transform_envelope_v3(&envelope).unwrap();
    assert!(batch.rollout_decisions_v14.is_empty());
    assert!(batch.rollback_decisions_v14.is_empty());
}
