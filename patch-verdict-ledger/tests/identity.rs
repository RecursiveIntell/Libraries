#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Cache identity: what a verdict key covers, and that bad input is an error.

use claim_ledger::{LedgerEvent, SupportState};
use llm_patch_loop::{default_policy, LoopConfig};
use patch_verdict_ledger::*;
use std::path::{Path, PathBuf};

const PATCH: &str = r#"{"patch_id":"6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11","summary":"fix add","notes":[],
 "edits":[{"path":"lib.sh","mode":"Modify","ops":[{"Replace":{"range":{"start":2,"end_exclusive":3},"lines":["add() { echo $(($1 + $2)); }"]}}]}]}"#;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../llm-patch-loop/fixtures/calc")
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn an_edit_in_a_subdirectory_changes_the_project_digest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("top.txt"), "a").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/deep.rs"), "fn a() {}").unwrap();
    let before = project_digest(dir.path()).unwrap();
    std::fs::write(dir.path().join("sub/deep.rs"), "fn b() {}").unwrap();
    assert_ne!(before, project_digest(dir.path()).unwrap());
}

#[test]
fn the_digest_is_stable_and_binds_the_relative_path_not_just_the_name() {
    let a = tempfile::tempdir().unwrap();
    std::fs::create_dir(a.path().join("x")).unwrap();
    std::fs::write(a.path().join("x/f.txt"), "same").unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::create_dir(b.path().join("y")).unwrap();
    std::fs::write(b.path().join("y/f.txt"), "same").unwrap();
    assert_eq!(
        project_digest(a.path()).unwrap(),
        project_digest(a.path()).unwrap()
    );
    assert_ne!(
        project_digest(a.path()).unwrap(),
        project_digest(b.path()).unwrap()
    );
}

#[test]
fn git_and_target_are_not_part_of_project_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "x").unwrap();
    let before = project_digest(dir.path()).unwrap();
    std::fs::create_dir(dir.path().join("target")).unwrap();
    std::fs::write(dir.path().join("target/junk"), "build output").unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), "ref").unwrap();
    assert_eq!(before, project_digest(dir.path()).unwrap());
}

#[cfg(unix)]
#[test]
fn a_symlink_is_hashed_by_its_target_and_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "one").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link")).unwrap();
    let before = project_digest(dir.path()).unwrap();
    // Changing the file the link points at must not change the key (not followed).
    std::fs::write(outside.path().join("secret"), "two").unwrap();
    assert_eq!(before, project_digest(dir.path()).unwrap());
    // Re-pointing the link does.
    std::fs::remove_file(dir.path().join("link")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("other"), dir.path().join("link")).unwrap();
    assert_ne!(before, project_digest(dir.path()).unwrap());
}

#[test]
fn an_unreadable_or_missing_directory_is_an_error_not_a_panic() {
    assert!(project_digest(Path::new("/nonexistent-dir-for-test")).is_err());
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_an_error_and_never_treated_as_unchanged() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("locked");
    std::fs::write(&f, "x").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&f).is_ok() {
        // Running as a user that can read anything (e.g. root): nothing to prove.
        return;
    }
    assert!(project_digest(dir.path()).is_err());
}

#[test]
fn malformed_keys_are_rejected_when_parsed() {
    for bad in [
        "",
        "short",
        "nocolon",
        ":abc",
        "abc:",
        "ZZ:11",
        "ab:cd:ef",
        "ABCDEF:abcdef",
    ] {
        assert!(VerdictKey::parse(bad).is_err(), "{bad:?} must be rejected");
    }
    let ok = VerdictKey::parse("abcdef:012345").unwrap();
    assert_eq!(ok.to_string(), "abcdef:012345");
    assert_eq!((ok.project(), ok.patch()), ("abcdef", "012345"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_for_a_real_project_uses_the_full_digests() {
    let key = VerdictLedger::key_for(&fixture(), PATCH).unwrap();
    assert_eq!(
        key.project().len(),
        64,
        "project half must not be truncated"
    );
    assert!(key.patch().len() >= 32);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subdirectory_edit_invalidates_a_cached_pass_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    copy_tree(&fixture(), dir.path());
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/data.txt"), "1").unwrap();
    let mut ledger = VerdictLedger::default();
    let host = LoopConfig::unsandboxed_host_dev();
    let a = ledger
        .evaluate(dir.path(), PATCH, &default_policy(), &host)
        .await
        .unwrap();
    assert!(!a.from_cache);
    let again = ledger
        .evaluate(dir.path(), PATCH, &default_policy(), &host)
        .await
        .unwrap();
    assert!(again.from_cache);
    std::fs::write(dir.path().join("sub/data.txt"), "2").unwrap();
    let after = ledger
        .evaluate(dir.path(), PATCH, &default_policy(), &host)
        .await
        .unwrap();
    assert!(
        !after.from_cache,
        "a changed subdirectory file must not be answered from the cache"
    );
    assert_eq!(ledger.check_runs, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_containment_refusal_is_an_error_and_is_never_cached_as_a_verdict() {
    let dir = tempfile::tempdir().unwrap();
    copy_tree(&fixture(), dir.path());
    let mut ledger = VerdictLedger::default();
    let refused = ledger
        .evaluate(dir.path(), PATCH, &default_policy(), &LoopConfig::default())
        .await;
    assert!(refused.is_err());
    assert!(
        ledger.entries.is_empty(),
        "no verdict may be recorded for a run that never happened"
    );
    assert_eq!(ledger.check_runs, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn persisted_ledger_round_trips_every_outcome_exactly() {
    let key = |c: char| VerdictKey::new(c.to_string().repeat(8), c.to_string().repeat(8)).unwrap();
    let mut ledger = VerdictLedger::default();
    ledger.record(key('a'), Outcome::Passed).unwrap();
    ledger
        .record(
            key('b'),
            Outcome::Failed {
                effect_hashes: vec!["h1".into(), "h2".into()],
            },
        )
        .unwrap();
    ledger
        .record(key('c'), Outcome::Rejected("path '../x' escapes".into()))
        .unwrap();
    let rebuilt = VerdictLedger::from_entries(ledger.entries.clone()).unwrap();
    assert_eq!(rebuilt.lookup(&key('a')), Some(&Outcome::Passed));
    assert_eq!(
        rebuilt.lookup(&key('b')),
        Some(&Outcome::Failed {
            effect_hashes: vec!["h1".into(), "h2".into()]
        })
    );
    assert_eq!(
        rebuilt.lookup(&key('c')),
        Some(&Outcome::Rejected("path '../x' escapes".into()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_or_truncated_ledger_is_an_error_not_a_panic() {
    let mut ledger = VerdictLedger::default();
    let k = VerdictKey::new("a".repeat(8), "b".repeat(8)).unwrap();
    ledger.record(k, Outcome::Passed).unwrap();

    let mut flipped = ledger.entries.clone();
    if let LedgerEvent::SupportJudgment { support_state, .. } = &mut flipped[1].event {
        *support_state = SupportState::Contradicted;
    }
    assert!(VerdictLedger::from_entries(flipped).is_err());

    let mut broken_key = ledger.entries.clone();
    if let LedgerEvent::ClaimAdded { source_id, .. } = &mut broken_key[0].event {
        *source_id = "not hex!".into();
    }
    assert!(VerdictLedger::from_entries(broken_key).is_err());

    // A judgment whose claim was cut off.
    assert!(VerdictLedger::from_entries(ledger.entries[1..].to_vec()).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn rejudge_appends_and_the_last_judgment_wins_after_a_rebuild() {
    let key = VerdictKey::new("a".repeat(8), "b".repeat(8)).unwrap();
    let mut ledger = VerdictLedger::default();
    ledger.record(key.clone(), Outcome::Passed).unwrap();
    let before = ledger.entries.len();
    ledger
        .rejudge(
            &key,
            Outcome::Failed {
                effect_hashes: vec!["h".into()],
            },
        )
        .unwrap();
    assert_eq!(
        ledger.entries.len(),
        before + 1,
        "append-only: one new judgment, nothing rewritten"
    );
    assert_eq!(
        ledger.lookup(&key),
        Some(&Outcome::Failed {
            effect_hashes: vec!["h".into()]
        })
    );
    let rebuilt = VerdictLedger::from_entries(ledger.entries.clone()).unwrap();
    assert_eq!(
        rebuilt.lookup(&key),
        Some(&Outcome::Failed {
            effect_hashes: vec!["h".into()]
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rejudge_refuses_unknown_keys_and_policy_rejections() {
    let mut ledger = VerdictLedger::default();
    let unknown = VerdictKey::new("a".repeat(8), "b".repeat(8)).unwrap();
    assert!(ledger.rejudge(&unknown, Outcome::Passed).is_err());
    let rejected = VerdictKey::new("c".repeat(8), "d".repeat(8)).unwrap();
    ledger
        .record(rejected.clone(), Outcome::Rejected("path escapes".into()))
        .unwrap();
    assert!(ledger.rejudge(&rejected, Outcome::Passed).is_err());
    assert!(ledger
        .rejudge(&rejected, Outcome::Rejected("x".into()))
        .is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_and_rebuilt_cache_cannot_cross_policy_or_execution_basis() {
    let project = fixture();
    let host = LoopConfig::unsandboxed_host_dev();
    let permissive = default_policy();
    let mut strict = default_policy();
    strict.forbidden_paths.push("lib.sh".into());

    let mut ledger = VerdictLedger::default();
    let pass = ledger
        .evaluate(&project, PATCH, &permissive, &host)
        .await
        .unwrap();
    assert_eq!(pass.outcome, Outcome::Passed);
    let rejected = ledger
        .evaluate(&project, PATCH, &strict, &host)
        .await
        .unwrap();
    assert!(matches!(rejected.outcome, Outcome::Rejected(_)));
    assert!(!rejected.from_cache);
    assert_ne!(pass.key, rejected.key);
    assert_eq!(ledger.check_runs, 1);

    let mut rebuilt = VerdictLedger::from_entries(ledger.entries).unwrap();
    let again = rebuilt
        .evaluate(&project, PATCH, &strict, &host)
        .await
        .unwrap();
    assert!(matches!(again.outcome, Outcome::Rejected(_)));
    assert!(again.from_cache);
    let pass_again = rebuilt
        .evaluate(&project, PATCH, &permissive, &host)
        .await
        .unwrap();
    assert_eq!(pass_again.outcome, Outcome::Passed);
    assert!(pass_again.from_cache);
    let before = rebuilt.entries.len();
    assert!(rebuilt
        .evaluate(&project, PATCH, &permissive, &LoopConfig::default())
        .await
        .is_err());
    assert_eq!(rebuilt.entries.len(), before);
    assert_eq!(rebuilt.check_runs, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_unscoped_pass_is_history_not_a_cache_hit() {
    let project = fixture();
    let legacy = VerdictLedger::key_for(&project, PATCH).unwrap();
    let mut ledger = VerdictLedger::default();
    ledger.record(legacy.clone(), Outcome::Passed).unwrap();
    let mut rebuilt = VerdictLedger::from_entries(ledger.entries).unwrap();
    let mut strict = default_policy();
    strict.forbidden_paths.push("lib.sh".into());
    let verdict = rebuilt
        .evaluate(
            &project,
            PATCH,
            &strict,
            &LoopConfig::unsandboxed_host_dev(),
        )
        .await
        .unwrap();
    assert!(matches!(verdict.outcome, Outcome::Rejected(_)));
    assert!(!verdict.from_cache);
    assert_ne!(verdict.key, legacy);
    assert_eq!(rebuilt.lookup(&legacy), Some(&Outcome::Passed));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_judged_by_the_earlier_path_rules_is_judged_again() {
    let project = fixture();
    let policy = default_policy();
    let host = LoopConfig::unsandboxed_host_dev();
    let raw = PATCH.replace("\"lib.sh\"", "\"./lib.sh\"");
    let v1 = boundary_compiler::VersionedDigestV2::compute(&serde_json::json!({
        "schema": "patch-verdict-evaluation/v1",
        "project_digest": project_digest(&project).unwrap(),
        "policy": {
            "forbidden_paths": policy.forbidden_paths,
            "allow_test_modifications": policy.allow_test_modifications,
            "max_files_changed": policy.max_files_changed,
            "max_total_lines_changed": policy.max_total_lines_changed,
            "max_lines_changed_per_file": policy.max_lines_changed_per_file,
        },
        "execution": host.evaluation_basis(),
    }))
    .unwrap();
    let v1 = serde_json::to_value(&v1).unwrap()["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut ledger = VerdictLedger::default();
    ledger
        .record(
            VerdictKey::new(v1, patch_digest(&raw).unwrap()).unwrap(),
            Outcome::Passed,
        )
        .unwrap();

    let verdict = ledger.evaluate(&project, &raw, &policy, &host).await;
    let verdict = verdict.unwrap();

    assert!(!verdict.from_cache);
    assert!(matches!(verdict.outcome, Outcome::Rejected(_)));
}

#[test]
fn requested_backend_settings_are_part_of_evaluation_identity() {
    let project = fixture();
    let policy = default_policy();
    let host = LoopConfig::unsandboxed_host_dev();
    let mut changed = host.clone();
    if let llm_patch_loop::Execution::UnsandboxedHost(config) = &mut changed.execution {
        config.command_timeout_secs += 1;
    }
    let first = VerdictLedger::key_for_evaluation(&project, PATCH, &policy, &host).unwrap();
    let second = VerdictLedger::key_for_evaluation(&project, PATCH, &policy, &changed).unwrap();
    assert_ne!(first, second);
    assert_eq!(first.patch(), second.patch());
}
