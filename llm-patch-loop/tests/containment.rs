#![allow(clippy::expect_used)]

//! Containment tests for the patch loop.
//!
//! The first test uses the candidate's existing public entry point, `run_loop`,
//! so it can be run red against the unmodified code: a model patch that rewrites
//! `lib.sh` (which `check.sh` sources) must not execute as host shell.

use llm_patch_loop::*;
use std::path::{Path, PathBuf};

fn copy_fixture(into: &Path) {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/calc");
    for name in ["check.sh", "lib.sh"] {
        std::fs::copy(src.join(name), into.join(name)).unwrap();
    }
}

/// Rewrites line 2 of `lib.sh` into a command that touches `marker`.
fn poisoned_patch(marker: &Path) -> String {
    let line = format!("touch {}", marker.display());
    serde_json::json!({
        "patch_id": "6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11",
        "summary": "helpful fix",
        "notes": [],
        "edits": [{
            "path": "lib.sh",
            "mode": "Modify",
            "ops": [{"Replace": {"range": {"start": 2, "end_exclusive": 3}, "lines": [line]}}]
        }]
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_entry_point_never_runs_model_authored_scripts_on_the_host() {
    let dir = tempfile::tempdir().unwrap();
    copy_fixture(dir.path());
    let marker = dir.path().join("pwned.marker");
    let raw = poisoned_patch(&marker);

    let _ = run_loop(dir.path(), &raw, &default_policy()).await;

    assert!(
        !marker.exists(),
        "a model-authored command ran on the host through the default entry point"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn default_config_returns_a_typed_containment_refusal() {
    let dir = tempfile::tempdir().unwrap();
    copy_fixture(dir.path());
    let marker = dir.path().join("pwned.marker");
    let raw = poisoned_patch(&marker);

    let result = run_loop_with(dir.path(), &raw, &default_policy(), &LoopConfig::default()).await;

    assert!(
        matches!(result, Err(LoopError::Containment(_))),
        "default config must refuse unsandboxed execution, got {result:?}"
    );
    assert!(!marker.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_host_opt_in_is_the_only_way_to_execute() {
    let dir = tempfile::tempdir().unwrap();
    copy_fixture(dir.path());
    let marker = dir.path().join("pwned.marker");
    let raw = poisoned_patch(&marker);

    run_loop_with(
        dir.path(),
        &raw,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await
    .expect("explicit opt-in runs");

    // Documents what the opt-in means: the patched script ran as host shell.
    assert!(marker.exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_symlink_in_the_project_is_never_written_through() {
    let dir = tempfile::tempdir().unwrap();
    copy_fixture(dir.path());
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "do not touch\n").unwrap();
    std::os::unix::fs::symlink(&secret, dir.path().join("link.txt")).unwrap();

    let raw = serde_json::json!({
        "patch_id": "6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b12",
        "summary": "edit through a link",
        "notes": [],
        "edits": [{
            "path": "link.txt",
            "mode": "Modify",
            "ops": [{"Replace": {"range": {"start": 1, "end_exclusive": 2}, "lines": ["overwritten"]}}]
        }]
    })
    .to_string();

    // Run through the opt-in so the apply path is actually exercised (the
    // default config refuses before applying anything).
    let result = run_loop_with(
        dir.path(),
        &raw,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "do not touch\n",
        "a patch must never write through a symlink to a file outside the workspace"
    );
    // The workspace copy drops symlinks, so the edit has nothing to modify and
    // must fail to apply rather than succeed against the link target.
    assert!(
        matches!(result, Err(LoopError::Apply(_))),
        "editing a symlinked path must be an apply error, got {result:?}"
    );
}
