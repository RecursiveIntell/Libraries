#![allow(clippy::expect_used, clippy::unwrap_used)]
//! A changed project is a new key; a changed declared input under the same key is
//! withheld until rerun. Trusted local fixture only, so these use the host backend.

use agent_graph::applicability::{ApplicabilityState, DependencyKind};
use llm_patch_loop::LoopConfig;
use patch_verdict_ledger::Outcome;
use std::path::{Path, PathBuf};
use verdict_revalidation::*;

const GOOD: &str = r#"{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},
 "lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

fn fixture_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../llm-patch-loop/fixtures/calc");
    for name in ["check.sh", "lib.sh"] {
        std::fs::copy(src.join(name), dir.path().join(name)).unwrap();
    }
    dir
}

fn dep(path: &Path) -> DeclaredDep {
    DeclaredDep {
        path: path.to_path_buf(),
        kind: DependencyKind::ReadFootprint,
    }
}

fn host() -> LoopConfig {
    LoopConfig::unsandboxed_host_dev()
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_project_key_forces_cache_miss_and_fresh_evaluate() {
    let project = fixture_copy();
    let outside = tempfile::tempdir().unwrap();
    let manifest = outside.path().join("toolchain.txt");
    std::fs::write(&manifest, "1.100").unwrap();
    let deps = [dep(&manifest)];

    let mut ledger = RevalidatingLedger::default();
    let first = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(first.fresh_outcome, Some(Outcome::Passed));
    assert!(!first.requires_rerun);
    assert_eq!(ledger.ledger.check_runs, 1);

    // Drift a project-tree file -> the cache key changes -> cache miss, fresh
    // evaluation against a new key (the old key/snapshot is not reused).
    let lib_sh = project.path().join("lib.sh");
    let original = std::fs::read_to_string(&lib_sh).unwrap();
    std::fs::write(&lib_sh, "# changed key\nadd() { echo 0; }\n").unwrap();
    let report = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_ne!(
        report.key, first.key,
        "a drifted project tree yields a new key"
    );
    assert!(!report.requires_rerun);
    assert_eq!(report.graph_decision, ApplicabilityState::Reusable);
    // The drifted lib.sh makes add(2,3) return 0 instead of 5, so check fails.
    assert!(
        matches!(report.fresh_outcome, Some(Outcome::Failed { .. })),
        "{:?}",
        report.fresh_outcome
    );
    assert_eq!(
        ledger.ledger.check_runs, 2,
        "a cache miss runs the check again"
    );
    std::fs::write(&lib_sh, &original).unwrap();

    // Back to the original project -> back to the original key, still fresh.
    let after = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(after.key, first.key);
    assert_eq!(after.fresh_outcome, Some(Outcome::Passed));
}

#[tokio::test(flavor = "multi_thread")]
async fn same_key_changed_external_input_stays_failed_until_rerun() {
    let project = fixture_copy();
    let outside = tempfile::tempdir().unwrap();
    let manifest = outside.path().join("toolchain.txt");
    std::fs::write(&manifest, "1.100").unwrap();
    let deps = [dep(&manifest)];

    let mut ledger = RevalidatingLedger::default();
    let first = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(first.fresh_outcome, Some(Outcome::Passed));
    assert_eq!(ledger.ledger.check_runs, 1);

    // External input drifts; same key becomes stale and is never handed back.
    std::fs::write(&manifest, "1.101").unwrap();
    let stale = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert!(stale.requires_rerun);
    assert_eq!(stale.fresh_outcome, None);
    assert!(stale
        .changed_inputs
        .iter()
        .any(|c| c.contains("toolchain.txt")));
    assert_eq!(
        ledger.ledger.check_runs, 1,
        "staleness is reported, not run"
    );

    // Until the caller reruns, a fresh look is still not served.
    let again = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(again.fresh_outcome, None);
    assert!(again.requires_rerun);

    // After rerun the new judgment is appended and the snapshot refreshed.
    let redone = ledger
        .rerun(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(redone.fresh_outcome, Some(Outcome::Passed));
    let after = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert!(!after.requires_rerun);
    assert_eq!(after.fresh_outcome, Some(Outcome::Passed));
}
