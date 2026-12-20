#![allow(clippy::expect_used, clippy::unwrap_used)]
// Finding W2 (separate proof issue, NOT fixed by PR 183): a cache hit consults only the
// snapshot recorded at first evaluation, not the dependency declaration supplied now.
use agent_graph::applicability::DependencyKind;
use llm_patch_loop::LoopConfig;
use patch_verdict_ledger::Outcome;
use std::path::PathBuf;
use verdict_revalidation::*;

const GOOD: &str = r#"{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

fn fixture_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../llm-patch-loop/fixtures/calc");
    for name in ["check.sh", "lib.sh"] {
        std::fs::copy(src.join(name), dir.path().join(name)).unwrap();
    }
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn newly_declared_dependency_is_not_ignored_on_a_cache_hit() {
    let project = fixture_copy();
    let outside = tempfile::tempdir().unwrap();
    let tool = outside.path().join("toolchain.txt");
    std::fs::write(&tool, "1.100").unwrap();
    let cfg = LoopConfig::unsandboxed_host_dev();
    let mut ledger = RevalidatingLedger::default();
    // first evaluation: caller declared NO dependencies
    let first = ledger
        .evaluate(project.path(), GOOD, &[], &cfg)
        .await
        .unwrap();
    assert_eq!(first.fresh_outcome, Some(Outcome::Passed));
    // dependency the first evaluation never observed now changes
    std::fs::write(&tool, "9.999").unwrap();
    let dep = DeclaredDep {
        path: tool.clone(),
        kind: DependencyKind::ReadFootprint,
    };
    let second = ledger
        .evaluate(project.path(), GOOD, &[dep], &cfg)
        .await
        .unwrap();
    assert!(
        second.requires_rerun && second.fresh_outcome.is_none(),
        "caller now declares a dependency the stored snapshot never covered; reuse must not be silently granted: {:?}",
        (second.requires_rerun, &second.fresh_outcome, &second.changed_inputs)
    );
}
