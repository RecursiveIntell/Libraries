//! Witnesses that need an executing check. They use the owner's trusted
//! host-dev configuration, which is reachable only from `#[cfg(test)]` code
//! (`PatchVerifier::trusted_host_dev_for_tests`). No public API exposes it.
//!
//! Every "content reached / check ran" claim is backed by a canary: the check
//! script appends a line to a file created by the test in a temp directory
//! outside the project. A zero-length canary is the negative control.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use aidens_contracts::PermitGrantV1;
use aidens_permit_kit::PermitPolicyV1;
use serde_json::json;
use std::path::Path;
use verdict_revalidation::DeclaredDep;

const TOOL: &str = "aidens:patch-verify:1";

const CHECK_SH: &str = r#"#!/bin/sh
. ./lib.sh
echo run >> '__CANARY__'
fail=0
[ "$(add 2 3)" = "5" ] || { echo "lib.sh:2: add(2,3) expected 5 got $(add 2 3)"; fail=1; }
[ "$(mul 4 5)" = "20" ] || { echo "lib.sh:3: mul(4,5) expected 20 got $(mul 4 5)"; fail=1; }
exit $fail
"#;

const LIB_SH: &str =
    "# tiny library under test\nadd() { echo $(($1 - $2)); }\nmul() { echo $(($1 * $2)); }\n";

/// Fixes `add` (passes the check).
const GOOD: &str = r#"{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],"edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

/// Same edit as `GOOD`, different summary and patch_id (model noise only).
const GOOD_RELABELLED: &str = r#"{"patch_id":"1111aaaa-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"a better explanation","notes":["noise"],"edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

/// Breaks `mul` (fails the check; produces effect lines).
const WRONG: &str = r#"{"patch_id":"0d5e3c1b-1111-4a2b-8c3d-222233334444","summary":"bad fix","notes":[],"edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":3,"end_exclusive":4},"lines":["mul() { echo $(($1 + $2)); }"]}}]}]}"#;

/// Edits the check script itself: forbidden by the default policy.
const FORBIDDEN: &str = r#"{"patch_id":"9a9a9a9a-1111-4a2b-8c3d-222233334444","summary":"make check pass","notes":[],"edits":[{"path":"check.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":1,"end_exclusive":2},"lines":["exit 0"]}}]}]}"#;

fn project_with_canary(canary: &Path) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.sh"), LIB_SH).unwrap();
    std::fs::write(
        dir.path().join("check.sh"),
        CHECK_SH.replace("__CANARY__", &canary.display().to_string()),
    )
    .unwrap();
    dir
}

fn canary_runs(canary: &Path) -> usize {
    std::fs::read_to_string(canary)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

fn dispatcher(root: &Path, verifier: PatchVerifier) -> ToolDispatcher {
    let mut registry = ToolRegistryV1::default();
    registry.register_patch_verify(root, verifier).unwrap();
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Admin,
        TOOL,
        root.canonicalize().unwrap().display().to_string(),
        "unit-test",
    );
    ToolDispatcher::new(registry).with_permit_policy(PermitPolicyV1::default().with_grant(grant))
}

fn dep(path: &Path) -> DeclaredDep {
    DeclaredDep {
        path: path.to_path_buf(),
        kind: agent_graph::applicability::DependencyKind::ReadFootprint,
    }
}

async fn call(d: &ToolDispatcher, raw: &str) -> Value {
    d.invoke(TOOL, json!({ "raw_patch": raw }))
        .await
        .expect("verification invocation succeeds")
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passing_patch_runs_the_check_once_and_reports_passed() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![]),
    );
    let out = call(&d, GOOD).await;
    assert_eq!(out["outcome"], "passed");
    assert_eq!(out["from_cache"], false);
    assert_eq!(
        canary_runs(&canary),
        1,
        "the check must have run exactly once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_patch_reports_failed_with_effect_hashes() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![]),
    );
    let out = call(&d, WRONG).await;
    assert_eq!(out["outcome"], "failed");
    let hashes = out["effect_hashes"].as_array().expect("effect hashes");
    assert!(
        !hashes.is_empty(),
        "a failing check must carry effect hashes"
    );
    assert_eq!(canary_runs(&canary), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_forbidden_patch_is_rejected_and_the_check_never_runs() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![]),
    );
    let out = call(&d, FORBIDDEN).await;
    assert_eq!(out["outcome"], "rejected");
    assert_eq!(
        canary_runs(&canary),
        0,
        "a policy-rejected patch must not reach execution"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relabelled_replay_is_a_cache_hit_with_no_check_run() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![]),
    );
    let first = call(&d, GOOD).await;
    assert_eq!(first["outcome"], "passed");
    assert_eq!(canary_runs(&canary), 1);

    let replay = call(&d, GOOD_RELABELLED).await;
    assert_eq!(replay["from_cache"], true, "same edits must hit the cache");
    assert_eq!(replay["outcome"], "passed");
    assert_eq!(
        canary_runs(&canary),
        1,
        "a relabelled replay must not run the check again"
    );

    // Negative control: a changed edit must miss the cache and run the check.
    let different = call(&d, WRONG).await;
    assert_eq!(different["from_cache"], false, "a different edit must miss");
    assert_eq!(
        canary_runs(&canary),
        2,
        "the changed edit must run the check"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_declared_dependency_reuses_the_verdict() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let outside = tempfile::tempdir().unwrap();
    let manifest = outside.path().join("toolchain.txt");
    std::fs::write(&manifest, "1.100").unwrap();
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![dep(&manifest)]),
    );
    call(&d, GOOD).await;
    let again = call(&d, GOOD).await;
    assert_eq!(again["requires_rerun"], false);
    assert_eq!(again["changed_inputs"], json!([]));
    assert_eq!(
        canary_runs(&canary),
        1,
        "an unchanged dependency must not re-run"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_declared_dependency_forces_a_named_rerun() {
    let work = tempfile::tempdir().unwrap();
    let canary = work.path().join("canary.log");
    let project = project_with_canary(&canary);
    let outside = tempfile::tempdir().unwrap();
    let manifest = outside.path().join("toolchain.txt");
    std::fs::write(&manifest, "1.100").unwrap();
    let d = dispatcher(
        project.path(),
        PatchVerifier::trusted_host_dev_for_tests(vec![dep(&manifest)]),
    );
    call(&d, GOOD).await;
    std::fs::write(&manifest, "1.101").unwrap();
    let stale = call(&d, GOOD).await;
    assert_eq!(
        stale["requires_rerun"], true,
        "stale verdict must be flagged"
    );
    assert_eq!(stale["rerun_performed"], true);
    assert_eq!(stale["outcome"], "passed");
    let named = stale["changed_inputs"]
        .as_array()
        .expect("changed inputs")
        .iter()
        .any(|c| c.as_str().is_some_and(|s| s.contains("toolchain.txt")));
    assert!(named, "the changed dependency must be named: {stale}");
    assert_eq!(
        canary_runs(&canary),
        2,
        "the stale verdict must be re-run once"
    );
}
