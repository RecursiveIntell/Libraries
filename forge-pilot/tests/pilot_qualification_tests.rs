//! P7 S7: replayable qualification of the Forge executor's terminal states.
//!
//! A fixed known-good and a fixed known-bad candidate are executed once each
//! by the real `forge-executor` binary on a Cargo fixture. Afterwards every
//! terminal state is reconstructed from disk alone — no experiment is re-run:
//!
//! - completed + good: evidence reads back and reopens through the canonical
//!   export/import owners with improvements >= 1, regressions == 0;
//! - completed + bad: evidence reopens with regressions >= 1 (a known-bad
//!   candidate is preserved as evidence, never silently dropped);
//! - failed: the record reads back as `Failed` with its error kind and no
//!   evidence is admitted for it;
//! - unknown: a reserved-but-unpublished (empty) result and a torn
//!   (partially written) result both read back as `TerminalUnknown`, never as
//!   absent or as a terminal outcome;
//! - never started: no result file reads back as `Absent`.
//!
//! The three executions (good, bad, failed) are the only effects; the
//! readback phase asserts every scratch tree is byte-identical before and
//! after it.
mod common;

use std::path::{Path, PathBuf};

use forge_pilot::forge_executor::{
    read_evidence, read_result, EvidenceReadError, ForgeExecutorIntentV1, ResultReadback,
    FORGE_EXECUTOR_INTENT_FILE, FORGE_EXECUTOR_INTENT_SCHEMA_V1, FORGE_EXECUTOR_RESULT_FILE,
};

const NAMESPACE: &str = "p7-s7-qualification";

struct Run {
    _dir: tempfile::TempDir,
    staged: PathBuf,
    scratch: PathBuf,
}

fn toolchain_bin() -> PathBuf {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let bin = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim()).join("bin");
    assert!(bin.join("cargo").is_file(), "no cargo in {}", bin.display());
    bin
}

fn stage(request_id: &str, candidate_line: &str) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let staged = root.join("staged");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let (fixture, mut patch) = common::write_patch_fixture(&staged);
    patch.patch_id = uuid::Uuid::from_u128(0x5_7);
    let forge_engine::EditOp::Replace { lines, .. } = &mut patch.edits[0].ops[0] else {
        panic!("fixture patch is a single Replace");
    };
    *lines = vec![candidate_line.to_string()];
    let intent = ForgeExecutorIntentV1 {
        schema: FORGE_EXECUTOR_INTENT_SCHEMA_V1.into(),
        request_id: request_id.into(),
        target_key: "p7-s7:add".into(),
        scope_namespace: NAMESPACE.into(),
        fixture_dir: fixture.strip_prefix(&staged).unwrap().display().to_string(),
        patch,
    };
    std::fs::write(
        staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    Run {
        _dir: dir,
        staged,
        scratch,
    }
}

fn execute_once(run: &Run) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            toolchain_bin().display().to_string(),
            run.staged.display().to_string(),
            run.scratch.display().to_string(),
        ])
        .output()
        .unwrap()
}

fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn completed(run: &Run) -> forge_pilot::forge_executor::ForgeExecutorResultV1 {
    match read_result(&run.scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        ResultReadback::Completed(record) => record,
        other => panic!("expected completed, got {other:?}"),
    }
}

#[tokio::test]
async fn fixed_good_and_bad_candidates_reopen_every_terminal_state_without_rerun() {
    // ── Effects: exactly two executions. ──
    // Good: the fixture's `a - b` is fixed to `a + b`. Bad: the candidate
    // breaks compilation of the target crate, so the patched side fails.
    let good = stage("p7-s7-good", "    a + b");
    let bad = stage("p7-s7-bad", "    a + b +");
    for (label, run) in [("good", &good), ("bad", &bad)] {
        let output = execute_once(run);
        assert!(
            output.status.code() == Some(0),
            "{label}: executor exit {:?}\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Failed: a real execution whose fixture is not a supported project at
    // run time (its manifest is removed after staging). The executor detects
    // this only after reserving the result, so it publishes a `failed` record
    // and exits 1.
    let failed = stage("p7-s7-failed", "    a + b");
    std::fs::remove_file(failed.staged.join("patch-fixture/Cargo.toml")).unwrap();
    let output = execute_once(&failed);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    // Unknown: the reservation exists but nothing was published (the state a
    // crash between reservation and publish leaves behind).
    let unknown = stage("p7-s7-unknown", "    a + b");
    std::fs::File::create(unknown.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap();
    // Torn: a partially written record (a writer that bypassed the atomic
    // publish, or disk corruption) must also read as unknown, never as absent
    // or as a terminal outcome.
    let torn = stage("p7-s7-torn", "    a + b");
    std::fs::write(
        torn.scratch.join(FORGE_EXECUTOR_RESULT_FILE),
        br#"{"schema":"forge-pilot.forge-executor-result/v2","status":"compl"#,
    )
    .unwrap();
    // Never started: nothing in scratch.
    let never = stage("p7-s7-never", "    a + b");

    let snapshots: Vec<_> = [&good, &bad, &failed, &unknown, &torn, &never]
        .iter()
        .map(|run| tree(&run.scratch))
        .collect();

    // ── Readback only from here on. ──
    let stores = tempfile::tempdir().unwrap();
    let forge = common::open_forge_store(stores.path());
    let memory = common::open_memory_store(stores.path());

    let good_result = completed(&good);
    assert!(good_result.checks_ran());
    assert!(
        good_result.improvements.unwrap_or(0) >= 1,
        "{good_result:?}"
    );
    assert_eq!(good_result.regressions, Some(0));
    let good_evidence = read_evidence(&good.scratch, &good_result).unwrap();
    forge_pilot::import_executor_evidence(&good_evidence, &forge, &memory)
        .await
        .unwrap();

    let bad_result = completed(&bad);
    assert!(bad_result.checks_ran());
    assert!(
        bad_result.regressions.unwrap_or(0) >= 1,
        "known-bad candidate must show a regression: {bad_result:?}"
    );
    let bad_evidence = read_evidence(&bad.scratch, &bad_result).unwrap();
    forge_pilot::import_executor_evidence(&bad_evidence, &forge, &memory)
        .await
        .unwrap();

    // Both runs reopen from the memory owner by run id, with their own counts.
    for (evidence, result) in [(&good_evidence, &good_result), (&bad_evidence, &bad_result)] {
        let reopened = forge_pilot::reopen_imported_run(&memory, NAMESPACE, &evidence.run_id, 50)
            .await
            .unwrap()
            .unwrap();
        let diff = reopened.experiment_diff.unwrap();
        assert_eq!(Some(diff.improvements), result.improvements);
        assert_eq!(Some(diff.regressions), result.regressions);
        assert_eq!(
            reopened.patch_hash.as_deref(),
            Some(evidence.patch_hash.as_str())
        );
    }
    assert_ne!(good_evidence.run_id, bad_evidence.run_id);
    assert_ne!(good_evidence.patch_hash, bad_evidence.patch_hash);

    match read_result(&failed.scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        ResultReadback::Failed(record) => {
            assert_eq!(record.error_kind.as_deref(), Some("unsupported_fixture"));
            assert_eq!(record.request_id, "p7-s7-failed");
            assert_eq!(
                read_evidence(&failed.scratch, &record).unwrap_err(),
                EvidenceReadError::NotCompleted
            );
        }
        other => panic!("expected failed, got {other:?}"),
    }
    assert_eq!(
        read_result(&unknown.scratch.join(FORGE_EXECUTOR_RESULT_FILE)),
        ResultReadback::TerminalUnknown
    );
    assert_eq!(
        read_result(&torn.scratch.join(FORGE_EXECUTOR_RESULT_FILE)),
        ResultReadback::TerminalUnknown
    );
    assert_eq!(
        read_result(&never.scratch.join(FORGE_EXECUTOR_RESULT_FILE)),
        ResultReadback::Absent
    );

    // Nothing was re-run: every scratch tree is byte-identical.
    for (run, before) in [&good, &bad, &failed, &unknown, &torn, &never]
        .iter()
        .zip(&snapshots)
    {
        assert_eq!(&tree(&run.scratch), before);
    }
}
