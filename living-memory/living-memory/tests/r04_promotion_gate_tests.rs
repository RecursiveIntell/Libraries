#![allow(clippy::expect_used)]

//! R04/R02 promotion-gate tests: promotion and canonical lifecycle derivation
//! must be backed by retained actual executions. These were the PR #111 gap
//! witnesses (duplicated trials, zero completed trials, invalid comparability,
//! dangling/absent raw artifact receipts, evidence age); each guard here has a
//! single-line mutant recorded under evidence/p2/r04fix/mutants.json.

use forge_engine::config::ForgeConfig;
use forge_engine::lab::emitters::AlgebraSpec;
use forge_engine::lab::evidence::{
    AssessmentCategory, BaselineOrPatch, ContradictionState, EvidenceAssessment, PairComparability,
    ReceiptKind, ReceiptRef, ReceiptStorage, SampleSupport, VerificationTrial,
};
use forge_engine::lab::promote::promote;
use forge_engine::store::db::ToolReceiptRow;
use forge_engine::{ExperimentEvidenceBundle, ForgeError, ForgeStore, ScoreVector};
use semantic_memory_forge::{PromotionState, VerificationLifecycleState};
use stack_ids::{AttemptId, TrialId};
use tempfile::TempDir;

fn clean_assessment() -> EvidenceAssessment {
    EvidenceAssessment {
        reproducibility: AssessmentCategory::Strong,
        isolation: AssessmentCategory::Strong,
        contradiction_state: ContradictionState::Clean,
        sample_support: SampleSupport::Sufficient,
    }
}

fn base_bundle() -> ExperimentEvidenceBundle {
    serde_json::from_value(serde_json::json!({
        "bundle_id": "gap-witness",
        "candidate_id": "cand",
        "eval_id": "eval:gap-witness",
        "version_id": "v0001",
        "scores": {
            "correctness": 1.0, "novelty": 0.0, "stability": 0.0,
            "weighted_total": 0.3, "cea_confidence": null,
            "cea_predicted_correctness": null
        },
        "hypotheses": [],
        "verification": null,
        "trace_id": null
    }))
    .unwrap()
}

fn trial(id: &str, side: BaselineOrPatch, completed: bool, receipts: &[&str]) -> VerificationTrial {
    VerificationTrial {
        trial_id: TrialId::new(id),
        attempt_id: AttemptId::new("attempt-gap"),
        baseline_or_patch: side,
        completed,
        receipts: receipts.iter().map(|r| (*r).to_string()).collect(),
    }
}

fn verified_bundle() -> ExperimentEvidenceBundle {
    let mut bundle = base_bundle();
    bundle.assessment = Some(clean_assessment());
    bundle.pair_comparability = Some(PairComparability {
        valid: true,
        violations: vec![],
    });
    bundle.verification_trials = vec![
        trial("trial-b", BaselineOrPatch::Baseline, true, &[]),
        trial("trial-p", BaselineOrPatch::Patched, true, &[]),
    ];
    bundle
}

/// Store with one candidate, a passing eval run, and `bundle` as the stored
/// canonical evidence bundle (written through the legacy insert, then the
/// canonical column replaced with the bundle's own canonical projection).
fn store_with_stored_bundle(bundle: &ExperimentEvidenceBundle) -> (TempDir, ForgeStore) {
    let dir = TempDir::new().unwrap();
    let store = ForgeStore::open(&dir.path().join("forge.db")).unwrap();
    let spec = serde_json::to_string(&AlgebraSpec::default()).unwrap();
    store
        .insert_candidate("cand", &spec, "[]", "active")
        .unwrap();
    let scores = ScoreVector {
        correctness: 1.0,
        novelty: 0.1,
        stability: 0.0,
        weighted_total: 0.30,
        cea_confidence: None,
        cea_predicted_correctness: None,
    };
    store
        .insert_eval_run(
            "eval-1",
            "cand",
            "task-1",
            "host",
            0,
            "mindstate:eval-1",
            "patch:eval-1",
            "sig:eval-1",
            &serde_json::to_string(&scores).unwrap(),
            "[]",
            "inline:test",
            None,
        )
        .unwrap();
    store
        .insert_candidate("forge-default-baseline", &spec, "[]", "active")
        .unwrap();
    let baseline_scores = ScoreVector {
        correctness: 0.0,
        weighted_total: 0.0,
        ..scores
    };
    store
        .insert_eval_run(
            "eval-default",
            "forge-default-baseline",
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
    store
        .insert_evidence_bundle(
            "bundle-gap",
            "cand",
            "eval:bundle-gap",
            "v0001",
            "trace:bundle-gap",
            "{}",
            "[]",
            None,
            None,
            Some(&serde_json::to_string(&clean_assessment()).unwrap()),
            "[]",
        )
        .unwrap();
    let canonical = serde_json::to_string(&bundle.to_canonical_evidence_bundle()).unwrap();
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "UPDATE evidence_bundles SET canonical_bundle_json = ?1 WHERE bundle_id = 'bundle-gap'",
        [canonical],
    )
    .unwrap();
    (dir, store)
}

fn promotion_outcome(bundle: &ExperimentEvidenceBundle) -> bool {
    let (_dir, store) = store_with_stored_bundle(bundle);
    promote(&store, "cand", &ForgeConfig::default()).is_ok()
}

fn criterion(store: &ForgeStore) -> String {
    match promote(store, "cand", &ForgeConfig::default()) {
        Err(ForgeError::PromotionFailed { criterion, .. }) => criterion,
        other => panic!("expected PromotionFailed, got {other:?}"),
    }
}

fn summary_of(bundle: &ExperimentEvidenceBundle) -> semantic_memory_forge::VerificationSummary {
    bundle
        .to_canonical_evidence_bundle()
        .verification_summary
        .expect("summary")
}

fn store_row_receipt(key: &str) -> ReceiptRef {
    ReceiptRef {
        receipt_id: "raw-stdout".into(),
        kind: ReceiptKind::TrialLog,
        storage: ReceiptStorage::StoreRow {
            table: "tool_receipts".into(),
            key: key.into(),
        },
        content_hash: blake3::hash(tool_receipt_row(key).raw_payload_json.as_bytes())
            .to_hex()
            .to_string(),
        trace_id: None,
        replay_handle: None,
    }
}

fn tool_receipt_row(receipt_id: &str) -> ToolReceiptRow {
    ToolReceiptRow {
        receipt_id: receipt_id.into(),
        tool_run_id: "run-1".into(),
        tool_name: "cargo".into(),
        tool_version: "1".into(),
        backend_kind: "Host".into(),
        input_digest: "in".into(),
        output_digest_or_refs_json: "[]".into(),
        policy_hash: "pol".into(),
        approval_state: "Approved".into(),
        host_identity: "host".into(),
        started_at: "2026-01-01T00:00:00Z".into(),
        finished_at: "2026-01-01T00:00:01Z".into(),
        trace_id: "trace".into(),
        trace_ctx_json: "{}".into(),
        attempt_id: "attempt-gap".into(),
        trial_id: "trial-b".into(),
        error_class: None,
        retry_owner: "Caller".into(),
        replay_link: None,
        provider_call_id: None,
        raw_payload_json: "{}".into(),
        recorded_at: "2026-01-01T00:00:01Z".into(),
        observation_scope: None,
    }
}

fn set_created_at(store: &ForgeStore, created_at: &str) {
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "UPDATE evidence_bundles SET created_at = ?1 WHERE bundle_id = 'bundle-gap'",
        [created_at],
    )
    .unwrap();
}

#[test]
fn gap_control_verified_comparable_bundle_promotes() {
    assert!(promotion_outcome(&verified_bundle()));
}

/// R02-N6: copied (duplicated) trial records are one observation, not N
/// independent trials.
#[test]
fn duplicated_trial_records_are_not_counted_as_independent_trials() {
    let original = trial("trial-original", BaselineOrPatch::Patched, true, &[]);
    let mut bundle = verified_bundle();
    bundle.verification_trials = vec![original.clone(), original.clone(), original];
    let canonical = bundle.to_canonical_evidence_bundle();
    let summary = canonical.verification_summary.as_ref().unwrap();
    assert_eq!(
        summary.completed_trial_count, 1,
        "three copies of one trial are one independent observation"
    );
    assert_eq!(
        canonical.trial_count, 1,
        "three copies of one trial are one independent observation"
    );
    // Control: two genuinely distinct trials still count as two.
    assert_eq!(summary_of(&verified_bundle()).completed_trial_count, 2);
}

/// Records that share a trial_id but contradict each other (here: completed
/// vs not completed) cannot establish a completed trial.
#[test]
fn contradictory_records_for_one_trial_id_do_not_count_as_completed() {
    let mut bundle = verified_bundle();
    bundle.verification_trials = vec![
        trial("trial-x", BaselineOrPatch::Patched, true, &[]),
        trial("trial-x", BaselineOrPatch::Patched, false, &[]),
    ];
    let summary = summary_of(&bundle);
    assert_eq!(summary.completed_trial_count, 0);
    assert_ne!(
        summary.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert!(!promotion_outcome(&bundle));
}

/// R04-N2: trials present, none completed -> promotion must be refused.
#[test]
fn gap_promote_refuses_bundle_with_no_completed_trials() {
    let mut bundle = verified_bundle();
    for t in &mut bundle.verification_trials {
        t.completed = false;
    }
    assert!(
        !promotion_outcome(&bundle),
        "promotion must not succeed on evidence with zero completed trials"
    );
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert_eq!(criterion(&store), "completed_trials");
}

/// R04-N7: invalid comparability -> promotion state must not be Eligible,
/// and promotion must be refused.
#[test]
fn gap_invalid_comparability_is_not_promotion_eligible() {
    let mut bundle = verified_bundle();
    bundle.pair_comparability = Some(PairComparability {
        valid: false,
        violations: vec!["baseline environment/provenance fingerprint drift".into()],
    });
    let summary = summary_of(&bundle);
    assert_ne!(
        summary.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert_ne!(
        summary.promotion_state,
        PromotionState::Eligible,
        "invalid comparability must not derive promotion eligibility"
    );
    assert_eq!(
        summary.promotion_state,
        PromotionState::Blocked {
            reason: "pair_comparability".into()
        }
    );
    assert!(!promotion_outcome(&bundle));
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert_eq!(criterion(&store), "pair_comparability");
}

/// Missing comparability verdict is unknown, not assumed valid.
#[test]
fn missing_comparability_verdict_is_not_promotion_eligible() {
    let mut bundle = verified_bundle();
    bundle.pair_comparability = None;
    let summary = summary_of(&bundle);
    assert_ne!(
        summary.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert_eq!(summary.promotion_state, PromotionState::NotPromoted);
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert_eq!(criterion(&store), "pair_comparability_missing");
}

/// Lifecycle and promotion state agree: whenever the derived promotion state
/// is Eligible the lifecycle is Verified.
#[test]
fn eligible_promotion_state_implies_verified_lifecycle() {
    let control = summary_of(&verified_bundle());
    assert_eq!(
        control.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert_eq!(control.promotion_state, PromotionState::Eligible);
}

/// R04-N6: a StoreRow receipt that does not resolve in the store must block
/// promotion; with the row present the same bundle promotes.
///
/// NOTE: the original gap test also asserted the *pure canonical projection*
/// is not Verified. `to_canonical_evidence_bundle()` has no store handle, so it
/// cannot resolve a `StoreRow`; that assertion is not honestly satisfiable
/// without new plumbing and is reported as remaining. `promote()` (which holds
/// the store) is the enforcing gate here.
#[test]
fn gap_missing_raw_artifact_receipt_is_not_qualified() {
    let mut bundle = verified_bundle();
    bundle.receipts = vec![store_row_receipt("absent-row")];
    bundle.verification_trials[0].receipts = vec!["raw-stdout".into()];
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert!(
        store.get_tool_receipt("absent-row").unwrap().is_none(),
        "fixture: the referenced raw artifact really is absent"
    );
    assert_eq!(criterion(&store), "raw_artifact");

    // Control: once the raw artifact row exists, the same bundle promotes.
    store
        .insert_tool_receipt(&tool_receipt_row("absent-row"))
        .unwrap();
    promote(&store, "cand", &ForgeConfig::default())
        .expect("with the raw artifact present the same bundle promotes");
}

/// A StoreRow naming a table this crate cannot resolve is refused, not
/// assumed present.
#[test]
fn store_row_receipt_in_unresolvable_table_is_refused() {
    let mut bundle = verified_bundle();
    let mut receipt = store_row_receipt("k");
    receipt.storage = ReceiptStorage::StoreRow {
        table: "some_other_table".into(),
        key: "k".into(),
    };
    bundle.receipts = vec![receipt];
    let (_dir, store) = store_with_stored_bundle(&bundle);
    // A tool_receipts row with the same key exists, but the receipt names a
    // different table, so that row is not its raw artifact.
    store.insert_tool_receipt(&tool_receipt_row("k")).unwrap();
    assert_eq!(criterion(&store), "raw_artifact");
}

#[test]
fn raw_artifact_store_row_payload_must_match_the_retained_blake3_digest() {
    let mut bundle = verified_bundle();
    bundle.verification_trials[0].receipts = vec!["raw-stdout".into()];
    bundle.receipts = vec![store_row_receipt("raw-row")];
    let (_dir, store) = store_with_stored_bundle(&bundle);
    let mut substituted = tool_receipt_row("raw-row");
    // Keep the key, output refs, and every other column. Even a semantically
    // equivalent JSON serialization is not the exact retained raw payload.
    substituted.raw_payload_json = "{ }".into();
    store.insert_tool_receipt(&substituted).unwrap();
    assert_eq!(criterion(&store), "raw_artifact");
    assert_eq!(store.count_promotions().unwrap(), 0);
}

#[test]
fn raw_artifact_inline_bytes_must_match_the_retained_blake3_digest() {
    let mut bundle = verified_bundle();
    bundle.verification_trials[0].receipts = vec!["raw-stdout".into()];
    let mut receipt = store_row_receipt("not-used");
    let expected = "évidence\r\n";
    receipt.storage = ReceiptStorage::Inline(expected.into());
    receipt.content_hash = blake3::hash(expected.as_bytes()).to_hex().to_string();
    bundle.receipts = vec![receipt.clone()];
    assert!(promotion_outcome(&bundle), "exact retained bytes must pass");

    receipt.storage = ReceiptStorage::Inline("évidence\n".into());
    bundle.receipts = vec![receipt];
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert_eq!(criterion(&store), "raw_artifact");
    assert_eq!(store.count_promotions().unwrap(), 0);
}

#[test]
fn raw_artifact_paths_require_a_custodian_even_with_a_matching_file() {
    let external = TempDir::new().unwrap();
    let existing = external.path().join("raw-log");
    std::fs::write(&existing, b"raw bytes").unwrap();
    for path in [existing, external.path().join("missing")] {
        let mut bundle = verified_bundle();
        bundle.verification_trials[0].receipts = vec!["raw-stdout".into()];
        let mut receipt = store_row_receipt("not-used");
        receipt.storage = ReceiptStorage::ArtifactPath(path.to_str().unwrap().into());
        receipt.content_hash = blake3::hash(b"raw bytes").to_hex().to_string();
        bundle.receipts = vec![receipt];
        let (_dir, store) = store_with_stored_bundle(&bundle);
        assert_eq!(criterion(&store), "raw_artifact");
        assert_eq!(store.count_promotions().unwrap(), 0);
    }
}

/// R04-N6 (dangling): a trial naming a receipt that the bundle does not carry.
#[test]
fn gap_trial_with_dangling_receipt_reference_is_not_qualified() {
    let mut bundle = verified_bundle();
    bundle.verification_trials[0].receipts = vec!["receipt-that-does-not-exist".into()];
    assert!(bundle.receipts.is_empty());
    let summary = summary_of(&bundle);
    assert_ne!(
        summary.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert_eq!(
        summary.promotion_state,
        PromotionState::Blocked {
            reason: "trial_receipt".into()
        }
    );
    let (_dir, store) = store_with_stored_bundle(&bundle);
    assert_eq!(criterion(&store), "trial_receipt");
}

/// The dangling check compares ids: carrying a *different* receipt does not
/// resolve the id the trial names, while carrying the named one does.
#[test]
fn trial_receipt_must_match_a_carried_receipt_id() {
    let inline = |id: &str| ReceiptRef {
        receipt_id: id.into(),
        kind: ReceiptKind::TrialLog,
        storage: ReceiptStorage::Inline("raw".into()),
        content_hash: blake3::hash(b"raw").to_hex().to_string(),
        trace_id: None,
        replay_handle: None,
    };
    let mut bundle = verified_bundle();
    bundle.verification_trials[0].receipts = vec!["wanted".into()];
    bundle.receipts = vec![inline("other")];
    let summary = summary_of(&bundle);
    assert_ne!(
        summary.lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert!(!promotion_outcome(&bundle));

    bundle.receipts = vec![inline("other"), inline("wanted")];
    assert_eq!(
        summary_of(&bundle).lifecycle_state,
        VerificationLifecycleState::Verified
    );
    assert!(promotion_outcome(&bundle));
}

/// R04-N8 (age): the contract defines no TTL, so the default applies none
/// (existing behaviour preserved). The operator-owned
/// `lab.promotion_max_evidence_age_secs` makes freshness an explicit
/// requirement.
#[test]
fn evidence_age_is_enforced_only_when_operator_sets_a_limit() {
    let (_dir, store) = store_with_stored_bundle(&verified_bundle());
    set_created_at(&store, "2001-01-01T00:00:00Z");

    let mut strict = ForgeConfig::default();
    strict.lab.promotion_max_evidence_age_secs = Some(3600);
    match promote(&store, "cand", &strict) {
        Err(ForgeError::PromotionFailed { criterion, .. }) => {
            assert_eq!(criterion, "evidence_age");
        }
        other => panic!("ancient evidence must be refused under an age limit: {other:?}"),
    }
    assert_eq!(store.count_promotions().unwrap(), 0);

    // Default policy: no TTL defined by the contract, behaviour unchanged.
    promote(&store, "cand", &ForgeConfig::default()).expect("default applies no age limit");
}

#[test]
fn fresh_evidence_passes_an_age_limit_and_future_or_garbled_dates_do_not() {
    let mut strict = ForgeConfig::default();
    strict.lab.promotion_max_evidence_age_secs = Some(3600);

    let (_dir, store) = store_with_stored_bundle(&verified_bundle());
    set_created_at(&store, &chrono::Utc::now().to_rfc3339());
    promote(&store, "cand", &strict).expect("fresh evidence is within the limit");

    for bad in [
        (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339(),
        "not-a-date".to_string(),
    ] {
        let (_dir, store) = store_with_stored_bundle(&verified_bundle());
        set_created_at(&store, &bad);
        match promote(&store, "cand", &strict) {
            Err(ForgeError::PromotionFailed { criterion, .. }) => {
                assert_eq!(criterion, "evidence_age", "{bad}");
            }
            other => panic!("{bad}: expected evidence_age refusal, got {other:?}"),
        }
    }
}
