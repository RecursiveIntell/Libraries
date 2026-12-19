#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Revalidation must notice changes the cache key does not cover, and say why.

use agent_graph::applicability::{ApplicabilityState, DependencyKind, Reason};
use llm_patch_loop::LoopConfig;
use patch_verdict_ledger::{Outcome, VerdictKey};
use std::path::{Path, PathBuf};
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

fn dep(path: &Path) -> DeclaredDep {
    DeclaredDep {
        path: path.to_path_buf(),
        kind: DependencyKind::ReadFootprint,
    }
}

fn host() -> LoopConfig {
    LoopConfig::unsandboxed_host_dev()
}

fn key() -> VerdictKey {
    VerdictKey::new("a".repeat(8), "b".repeat(8)).unwrap()
}

#[test]
fn an_unchanged_dependency_is_reusable_with_no_reasons() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("toolchain.txt");
    std::fs::write(&f, "1.100").unwrap();
    let snap = DependencySnapshot::capture(&[dep(&f)]).unwrap();
    let report = revalidate(&key(), &Outcome::Passed, &snap).unwrap();
    assert_eq!(report.graph_decision, ApplicabilityState::Reusable);
    assert!(report.reasons.is_empty());
    assert!(report.changed_inputs.is_empty());
    assert!(!report.requires_rerun);
    assert_eq!(report.fresh_outcome, Some(Outcome::Passed));
}

#[test]
fn a_changed_dependency_outside_the_project_is_stale_and_named() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("toolchain.txt");
    std::fs::write(&f, "1.100").unwrap();
    let snap = DependencySnapshot::capture(&[dep(&f)]).unwrap();
    std::fs::write(&f, "1.101").unwrap();

    let report = revalidate(&key(), &Outcome::Passed, &snap).unwrap();
    assert_ne!(report.graph_decision, ApplicabilityState::Reusable);
    assert!(report.requires_rerun);
    assert_eq!(
        report.fresh_outcome, None,
        "a stale verdict must never be handed back as fresh"
    );
    assert!(
        report.reasons.contains(&Reason::BasisChanged),
        "{:?}",
        report.reasons
    );
    assert!(
        report
            .changed_inputs
            .iter()
            .any(|c| c.contains("toolchain.txt") && c.contains("changed")),
        "the changed dependency must be named: {:?}",
        report.changed_inputs
    );
}

#[test]
fn a_deleted_dependency_requires_a_rerun_and_does_not_panic() {
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("input.txt");
    std::fs::write(&f, "x").unwrap();
    let snap = DependencySnapshot::capture(&[dep(&f)]).unwrap();
    std::fs::remove_file(&f).unwrap();

    let report = revalidate(&key(), &Outcome::Passed, &snap).unwrap();
    assert!(report.requires_rerun);
    assert_eq!(report.fresh_outcome, None);
    assert!(report
        .changed_inputs
        .iter()
        .any(|c| c.contains("input.txt") && c.contains("missing")));
    assert!(
        report.reasons.contains(&Reason::SourceMissing),
        "{:?}",
        report.reasons
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_dependency_is_never_called_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("locked.txt");
    std::fs::write(&f, "x").unwrap();
    let snap = DependencySnapshot::capture(&[dep(&f)]).unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&f).is_ok() {
        return; // privileged user: cannot make a file unreadable
    }
    let report = revalidate(&key(), &Outcome::Passed, &snap).unwrap();
    assert!(report.requires_rerun);
    assert_eq!(report.fresh_outcome, None);
    assert!(report
        .changed_inputs
        .iter()
        .any(|c| c.contains("unreadable")));
}

#[test]
fn capturing_a_missing_dependency_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    let err = DependencySnapshot::capture(&[dep(&outside.path().join("nope.txt"))]).unwrap_err();
    assert!(err.to_string().contains("does not exist"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_a_dependency_outside_the_cache_key_forces_a_rerun_and_rejudges() {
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

    // Same patch, different summary: a cache hit, nothing ran again.
    let relabelled = GOOD.replace("fix add", "a better explanation");
    let hit = ledger
        .evaluate(project.path(), &relabelled, &deps, &host())
        .await
        .unwrap();
    assert_eq!(hit.graph_decision, ApplicabilityState::Reusable);
    assert_eq!(hit.fresh_outcome, Some(Outcome::Passed));
    assert_eq!(
        ledger.ledger.check_runs, 1,
        "a fresh dependency must not trigger a check run"
    );

    // The project tree (and so the cache key) is unchanged; only the outside dependency moved.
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
        "evaluate reports staleness; it must not silently rerun"
    );

    // The caller re-runs; the new judgment is appended and the snapshot refreshed.
    let entries_before = ledger.ledger.entries.len();
    let redone = ledger
        .rerun(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert_eq!(redone.fresh_outcome, Some(Outcome::Passed));
    assert_eq!(ledger.ledger.entries.len(), entries_before + 1);
    assert_eq!(
        ledger.ledger.check_runs, 1,
        "rerun goes through the loop directly; verdict count is by evaluate"
    );
    let after = ledger
        .evaluate(project.path(), GOOD, &deps, &host())
        .await
        .unwrap();
    assert!(
        !after.requires_rerun,
        "after a rerun the new snapshot is current"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_containment_refusal_records_nothing() {
    let project = fixture_copy();
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("dep.txt");
    std::fs::write(&f, "1").unwrap();
    let mut ledger = RevalidatingLedger::default();
    let result = ledger
        .evaluate(project.path(), GOOD, &[dep(&f)], &LoopConfig::default())
        .await;
    assert!(result.is_err());
    assert!(ledger.ledger.entries.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cached_host_verdict_cannot_satisfy_refusing_configuration() {
    let project = fixture_copy();
    let mut ledger = RevalidatingLedger::default();
    let initial = ledger
        .evaluate(project.path(), GOOD, &[], &host())
        .await
        .unwrap();
    assert_eq!(initial.fresh_outcome, Some(Outcome::Passed));
    let before = ledger.ledger.entries.len();
    assert!(ledger
        .evaluate(project.path(), GOOD, &[], &LoopConfig::default())
        .await
        .is_err());
    assert!(ledger
        .rerun(project.path(), GOOD, &[], &LoopConfig::default())
        .await
        .is_err());
    assert_eq!(ledger.ledger.entries.len(), before);
    assert_eq!(ledger.ledger.check_runs, 1);
}
