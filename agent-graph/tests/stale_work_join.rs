//! Evidence join over the stale-work case. `Owner` answers from receipts it holds,
//! so a branch cannot vouch for itself.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use agent_graph::evidence_join::*;
use serde_json::json;
use std::collections::BTreeMap;

const R2: &str = "consumer-r2";

/// receipt -> (revision, executed checks, passed), evidence -> digest.
struct Owner {
    receipts: BTreeMap<&'static str, (&'static str, u64, bool)>,
    evidence: BTreeMap<&'static str, &'static str>,
    counterexamples: Vec<&'static str>,
    up: bool,
}

impl Owner {
    fn say(&self, ok: Option<bool>) -> OracleDecision {
        match (self.up, ok) {
            (false, _) | (_, None) => OracleDecision::Unavailable,
            (_, Some(true)) => OracleDecision::Confirmed,
            _ => OracleDecision::Rejected,
        }
    }
}

impl EvidenceJoinOracle for Owner {
    fn verify_check_receipt(&self, q: &CheckReceiptVerification) -> OracleDecision {
        // The declared status and count are ignored: only the held receipt counts.
        self.say(
            self.receipts
                .get(q.receipt_ref.as_str())
                .map(|r| r.0 == q.target_revision && r.1 > 0 && r.2),
        )
    }
    fn verify_evidence_support(&self, q: &EvidenceSupportVerification) -> OracleDecision {
        self.say(
            self.evidence
                .get(q.evidence_ref.as_str())
                .map(|d| q.evidence_digest.as_deref() == Some(*d)),
        )
    }
    fn verify_source_epoch_compatibility(
        &self,
        q: &SourceEpochCompatibilityVerification,
    ) -> OracleDecision {
        self.say(Some(q.source_epochs.len() == 1))
    }
    fn verify_cross_cutting_obligation(
        &self,
        _: &CrossCuttingObligationVerification,
    ) -> OracleDecision {
        self.say(Some(true))
    }
    fn validate_counterexample(&self, q: &CounterexampleVerification) -> OracleDecision {
        self.say(Some(
            self.counterexamples
                .contains(&q.counterexample_ref.as_str()),
        ))
    }
}

fn owner() -> Owner {
    Owner {
        receipts: BTreeMap::from([
            ("rc-consumer", (R2, 8, true)),
            ("rc-control", (R2, 8, true)),
            ("rc-old", ("consumer-r1", 8, true)),
            ("rc-empty", (R2, 0, true)),
            ("rc-fail", (R2, 8, false)),
        ]),
        evidence: BTreeMap::from([("ev-consumer", "d1"), ("ev-control", "d2")]),
        counterexamples: vec!["ce-5400"],
        up: true,
    }
}

fn branch(name: &str, receipt: &str) -> BranchEvidenceCandidate {
    BranchEvidenceCandidate {
        branch_ref: name.into(),
        obligation_refs: vec![format!("ob-{name}")],
        evidence: vec![EvidenceRefProjection {
            evidence_ref: format!("ev-{name}"),
            digest: Some(if name == "consumer" { "d1" } else { "d2" }.into()),
            scope: EvidenceScope::NaturalLanguage,
        }],
        required_checks: vec![RequiredCheckProjection {
            check_ref: format!("ck-{name}"),
            receipt_ref: Some(receipt.into()),
            status: Some("passed".into()),
            executed_count: Some(8),
        }],
        source_group_ref: format!("src-{name}"),
        source_epoch: "library-v2".into(),
        mandatory_gap_refs: vec![],
        counterexample_refs: vec![],
        abstained: false,
        native_completed: true,
        status: Some("passed".into()),
        support_score: Some(1.0),
        payload: json!({}),
    }
}

/// The host fixes the mandatory set first; the join itself cannot notice an absent branch.
fn admit(branches: &[BranchEvidenceCandidate]) -> Result<(), String> {
    for want in ["consumer", "control"] {
        let b = branches
            .iter()
            .find(|b| b.branch_ref == want)
            .ok_or(format!("missing branch {want}"))?;
        if b.required_checks.is_empty() || b.evidence.is_empty() {
            return Err(format!("branch {want} has no required check or evidence"));
        }
    }
    let groups: std::collections::BTreeSet<_> =
        branches.iter().map(|b| &b.source_group_ref).collect();
    (groups.len() == branches.len())
        .then_some(())
        .ok_or("repeated source group".into())
}

fn join(branches: Vec<BranchEvidenceCandidate>, o: &Owner, exhausted: bool) -> EvidenceJoinResult {
    let j = EvidenceJoin::default();
    let seed = EvidenceJoinSeed {
        target_revision: R2.into(),
        claim: ClaimProjection {
            claim_ref: "consumer returns cents".into(),
            scope: ClaimScope::NaturalLanguage,
        },
        branches,
        cross_cutting_obligation_refs: vec![],
        budget: JoinBudgetProjection {
            exhausted,
            required_checks_remaining: usize::from(exhausted),
        },
    };
    j.resolve(&j.project(seed).unwrap(), o).unwrap()
}

fn pair(receipt: &str) -> Vec<BranchEvidenceCandidate> {
    vec![branch("consumer", receipt), branch("control", "rc-control")]
}

fn has(r: &EvidenceJoinResult, c: JoinReasonCode) -> bool {
    r.reasons.iter().any(|x| x.code == c)
}

#[test]
fn repaired_consumer_and_control_pass() {
    assert!(admit(&pair("rc-consumer")).is_ok());
    let r = join(pair("rc-consumer"), &owner(), false);
    assert_eq!(
        (r.disposition, r.independent_source_count),
        (JoinDisposition::Pass, 2)
    );
}

#[test]
fn stale_empty_failed_and_unknown_receipts_block_despite_a_passed_label() {
    for receipt in ["rc-old", "rc-empty", "rc-fail"] {
        let r = join(pair(receipt), &owner(), false);
        assert_eq!(r.disposition, JoinDisposition::Blocked, "{receipt}");
        assert!(has(&r, JoinReasonCode::CheckReceiptRejected));
        assert_eq!(r.reasons.len(), 1, "the control branch stays clean");
    }
    assert!(has(
        &join(pair("rc-nobody"), &owner(), false),
        JoinReasonCode::CheckVerifierUnavailable
    ));
}

#[test]
fn a_validated_counterexample_beats_agreeing_branches() {
    let mut b = pair("rc-consumer");
    b[0].counterexample_refs = vec!["ce-5400".into()];
    let r = join(b, &owner(), false);
    assert_eq!(r.disposition, JoinDisposition::Reopen);
    assert_eq!(r.validated_counterexample_refs, vec!["ce-5400"]);
}

#[test]
fn unavailable_owner_mixed_epochs_and_spent_budget_never_pass() {
    let mut down = owner();
    down.up = false;
    let r = join(pair("rc-consumer"), &down, false);
    assert!(r.disposition != JoinDisposition::Pass && r.unknown_or_unavailable);
    let mut mixed = pair("rc-consumer");
    mixed[1].source_epoch = "library-v1".into();
    let r = join(mixed, &owner(), false);
    assert!(
        r.disposition != JoinDisposition::Pass && has(&r, JoinReasonCode::SourceEpochIncompatible)
    );
    assert!(has(
        &join(pair("rc-consumer"), &owner(), true),
        JoinReasonCode::BudgetExhausted
    ));
}

#[test]
fn unsupported_evidence_does_not_pass() {
    let mut b = pair("rc-consumer");
    b[0].evidence[0].digest = Some("other".into());
    assert_eq!(
        join(b, &owner(), false).disposition,
        JoinDisposition::Unsupported
    );
}

#[test]
fn host_admission_catches_what_the_join_cannot() {
    let only = vec![branch("control", "rc-control")];
    assert_eq!(
        join(only.clone(), &owner(), false).disposition,
        JoinDisposition::Pass,
        "the join alone accepts a missing branch"
    );
    assert!(admit(&only).is_err());
    let mut empty = pair("rc-consumer");
    empty[0].required_checks.clear();
    assert_eq!(
        join(empty.clone(), &owner(), false).disposition,
        JoinDisposition::Pass,
        "the join alone accepts zero checks"
    );
    assert!(admit(&empty).is_err());
    let mut copied = pair("rc-consumer");
    copied[1].source_group_ref = copied[0].source_group_ref.clone();
    assert_eq!(
        join(copied.clone(), &owner(), false).independent_source_count,
        1
    );
    assert!(admit(&copied).is_err());
}
