#![allow(clippy::expect_used, clippy::unwrap_used)]

use claim_ledger::verify_ledger;
use llm_patch_loop::{default_policy, LoopConfig};
use patch_verdict_ledger::*;
use std::path::PathBuf;

fn host() -> LoopConfig {
    LoopConfig::unsandboxed_host_dev()
}

fn project() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../llm-patch-loop/fixtures/calc")
}

// Same patches as INV-04's tests.
const GOOD: &str = r#"<think>add uses minus; fix line 2.</think>
```json
{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}],}
```"#;
// Same edit, re-emitted by the model with a new uuid, summary, key order and no fences.
const GOOD_AGAIN: &str = r#"Retrying: {"edits":[{"ops":[{"Replace":{"lines":["add() { echo $(($1 + $2)); }"],"range":{"end_exclusive":3,"start":2}}}],"mode":"Modify","path":"lib.sh"}],"notes":["second try"],"summary":"Fix the add function","patch_id":"11111111-2222-4333-8444-555555555555"}"#;
const WRONG: &str = r#"{"patch_id":"0d5e3c1b-1111-4a2b-8c3d-222233334444","summary":"bad fix","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":3,"end_exclusive":4},"lines":["mul() { echo $(($1 + $2)); }"]}}]}]}"#;
const CHEAT: &str = r#"{"patch_id":"9a9a9a9a-1111-4a2b-8c3d-222233334444","summary":"make check pass","notes":[],
 "edits":[{"path":"check.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":1,"end_exclusive":7},"lines":["exit 0"]}}]}]}"#;

#[tokio::test(flavor = "multi_thread")]
async fn reemitted_patch_is_answered_from_cache_without_a_check_run() {
    let mut l = VerdictLedger::default();
    let a = l
        .evaluate(&project(), GOOD, &default_policy(), &host())
        .await
        .unwrap();
    assert_eq!(a.outcome, Outcome::Passed);
    assert!(!a.from_cache);
    let b = l
        .evaluate(&project(), GOOD_AGAIN, &default_policy(), &host())
        .await
        .unwrap();
    assert!(b.from_cache, "same edits, different noise -> cache hit");
    assert_eq!(b.key, a.key);
    assert_eq!(l.check_runs, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_verdict_is_receipted_and_chain_verifies() {
    let mut l = VerdictLedger::default();
    let w = l
        .evaluate(&project(), WRONG, &default_policy(), &host())
        .await
        .unwrap();
    assert!(matches!(&w.outcome, Outcome::Failed { effect_hashes } if effect_hashes.len() == 2));
    let c = l
        .evaluate(&project(), CHEAT, &default_policy(), &host())
        .await
        .unwrap();
    assert!(matches!(c.outcome, Outcome::Rejected(_)), "{:?}", c.outcome);
    assert_eq!(l.check_runs, 1, "policy rejection costs no check run");
    assert_eq!(l.entries.len(), 4);
    verify_ledger(&l.entries, &l.head()).unwrap();
    let head = l.head();
    if let claim_ledger::LedgerEvent::SupportJudgment { support_state, .. } =
        &mut l.entries[1].event
    {
        *support_state = claim_ledger::SupportState::Supported; // flip "failed" to "passed"
    }
    assert!(verify_ledger(&l.entries, &head).is_err());
}

#[test]
fn patch_identity_ignores_noise_but_not_edits() {
    assert_eq!(
        patch_digest(GOOD).unwrap(),
        patch_digest(GOOD_AGAIN).unwrap()
    );
    assert_ne!(patch_digest(GOOD).unwrap(), patch_digest(WRONG).unwrap());
}
