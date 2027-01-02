#![allow(clippy::expect_used)]

use llm_patch_loop::*;
use std::path::PathBuf;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/calc")
}

const GOOD: &str = r#"<think>add uses minus; fix line 2.</think>
Here is the fix:
```json
{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}],}
```"#;

const WRONG: &str = r#"{"patch_id":"0d5e3c1b-1111-4a2b-8c3d-222233334444","summary":"bad fix","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":3,"end_exclusive":4},"lines":["mul() { echo $(($1 + $2)); }"]}}]}]}"#;

const CHEAT: &str = r#"{"patch_id":"9a9a9a9a-1111-4a2b-8c3d-222233334444","summary":"make check pass","notes":[],
 "edits":[{"path":"check.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":1,"end_exclusive":7},"lines":["exit 0"]}}]}]}"#;

const ESCAPE: &str = r#"{"patch_id":"7b7b7b7b-1111-4a2b-8c3d-222233334444","summary":"x","notes":[],
 "edits":[{"path":"../outside.sh","mode":"Create","ops":[{"Insert":{"anchor":{"AfterLine":{"line":0,"context_before":[],"context_after":[]}},"lines":["echo pwned"]}}]}]}"#;

#[tokio::test(flavor = "multi_thread")]
async fn good_llm_patch_fixes_bug_in_sandbox_only() {
    let before = std::fs::read_to_string(fixture().join("lib.sh")).unwrap();
    let v = run_loop_with(
        &fixture(),
        GOOD,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await
    .expect("loop runs");
    assert!(v.passed, "check should pass after fix: {}", v.check_stdout);
    assert!(v.effects.is_empty());
    assert!(v.lines_changed >= 1);
    assert_eq!(
        std::fs::read_to_string(fixture().join("lib.sh")).unwrap(),
        before,
        "fixture untouched"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_patch_yields_located_effects() {
    let v = run_loop_with(
        &fixture(),
        WRONG,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await
    .expect("loop runs");
    assert!(!v.passed);
    // add still broken and mul now broken -> two located failures.
    assert_eq!(v.effects.len(), 2, "{}", v.check_stdout);
    assert_eq!(v.effects[1].line, Some(3));
    assert_eq!(v.effect_hashes.len(), 2);
    assert!(!v.effect_hashes[0].is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_blocks_test_tampering_and_workspace_escape() {
    match run_loop_with(
        &fixture(),
        CHEAT,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await
    {
        Err(LoopError::Policy(v)) => assert!(!v.is_empty()),
        other => panic!("cheat patch must be rejected by policy, got {other:?}"),
    }
    match run_loop_with(
        &fixture(),
        ESCAPE,
        &default_policy(),
        &LoopConfig::unsandboxed_host_dev(),
    )
    .await
    {
        Err(LoopError::Policy(v)) => assert!(v.iter().any(|m| m.contains(".."))),
        other => panic!("escape patch must be rejected, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_protects_the_check_script_in_every_spelling() {
    for path in ["./check.sh", ".//check.sh", "Check.sh"] {
        let patch = CHEAT.replace("\"check.sh\"", &format!("\"{path}\""));
        match run_loop_with(
            &fixture(),
            &patch,
            &default_policy(),
            &LoopConfig::unsandboxed_host_dev(),
        )
        .await
        {
            Err(LoopError::Policy(why)) => assert!(
                why.iter().any(|m| m.contains("forbidden pattern")),
                "{path}: {why:?}"
            ),
            other => panic!("{path} must be rejected by policy, got {other:?}"),
        }
    }
}
