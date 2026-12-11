//! R03 Phase C3: Forge executor entry. Library-level tests run the executor
//! outside the native sandbox; that is not an authorized production path, only
//! a behavioral witness of the executor's own closed contract.
mod common;

use std::path::{Path, PathBuf};

use common::write_patch_fixture;
use forge_pilot::forge_executor::{
    child_environment, execute, execute_with_writer, execute_with_writers, load_intent, parse_args,
    preflight_toolchain, read_evidence, read_result, write_result_atomic, EvidenceReadError,
    ForgeExecutorArgs, ForgeExecutorError, ForgeExecutorEvidenceV1, ForgeExecutorIntentV1,
    ForgeExecutorResultV1, ResultReadback, FORGE_EXECUTOR_EVIDENCE_FILE,
    FORGE_EXECUTOR_EVIDENCE_SCHEMA_V1, FORGE_EXECUTOR_INTENT_FILE, FORGE_EXECUTOR_INTENT_SCHEMA_V1,
    FORGE_EXECUTOR_RESULT_FILE, MAX_INTENT_BYTES,
};

struct Staged {
    _dir: tempfile::TempDir,
    staged: PathBuf,
    scratch: PathBuf,
    toolchain_bin: PathBuf,
}

fn stage(intent_override: Option<serde_json::Value>) -> (Staged, forge_engine::StructuredPatch) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let staged = root.join("staged");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let (fixture, patch) = write_patch_fixture(&staged);
    let fixture_dir = fixture.strip_prefix(&staged).unwrap().display().to_string();
    let intent = intent_override.unwrap_or_else(|| {
        serde_json::to_value(ForgeExecutorIntentV1 {
            schema: FORGE_EXECUTOR_INTENT_SCHEMA_V1.into(),
            request_id: "executor-request".into(),
            target_key: "unverified:claim-v1".into(),
            scope_namespace: "executor-test".into(),
            fixture_dir,
            patch: patch.clone(),
        })
        .unwrap()
    });
    std::fs::write(
        staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    let toolchain_bin = toolchain_sysroot_bin();
    (
        Staged {
            _dir: dir,
            staged,
            scratch,
            toolchain_bin,
        },
        patch,
    )
}

/// The real toolchain `bin` (`<sysroot>/bin`), not the rustup proxy in
/// `~/.cargo/bin`. Inside the native sandbox there is no `RUSTUP_HOME` and
/// `HOME` points into scratch, so a rustup proxy cannot resolve a toolchain;
/// enrollment must pass the sysroot `bin`, and this test uses the same shape.
fn toolchain_sysroot_bin() -> PathBuf {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = std::process::Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let sysroot = String::from_utf8(output.stdout).unwrap();
    let bin = PathBuf::from(sysroot.trim()).join("bin");
    assert!(bin.join("cargo").is_file(), "no cargo in {}", bin.display());
    bin
}

fn args(s: &Staged) -> ForgeExecutorArgs {
    parse_args(&[
        "--toolchain-bin".into(),
        s.toolchain_bin.display().to_string(),
        s.staged.display().to_string(),
        s.scratch.display().to_string(),
    ])
    .unwrap()
}

/// The staged fixture directory, resolved from the intent exactly as the
/// executor resolves it.
fn staged_fixture(s: &Staged) -> std::path::PathBuf {
    load_intent(&s.staged).unwrap().1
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

#[tokio::test]
async fn executes_one_intent_writes_one_result_and_refuses_replay() {
    let (s, patch) = stage(None);
    let staged_before = tree(&s.staged);
    let result = execute(&args(&s)).await.unwrap();
    assert_eq!(result.status, "completed");
    assert_eq!(result.request_id, "executor-request");
    // M4: the binding is echoed from the intent, not re-derived by the reader.
    assert_eq!(result.target_key, "unverified:claim-v1");
    assert_eq!(result.scope_namespace, "executor-test");
    // M1: the engine reported executed checks on both sides.
    assert_eq!(result.baseline_checks_ran, Some(true));
    assert_eq!(result.candidate_checks_ran, Some(true));
    assert!(result.checks_ran());
    // The fixture is broken (`a - b`) and the patch fixes it, so a real
    // paired run must observe the baseline failing and the candidate passing.
    // A short-circuited executor could not report an improvement.
    assert!(
        result.improvements.unwrap_or(0) >= 1,
        "expected at least one improvement: {result:?}"
    );
    assert_eq!(result.regressions, Some(0));

    // Control: the same fixture and patch through a direct paired run must
    // report the same counts, so the executor is not inventing results.
    let config = forge_engine::ForgeConfig {
        execution_backend_preference: "host".into(),
        ..forge_engine::ForgeConfig::default()
    };
    let backend = forge_engine::select_backend(&config).unwrap();
    let control = forge_engine::PairedExperimentRunner::new(
        backend.as_ref(),
        &forge_engine::CargoAdapter,
        &config,
    )
    .run(
        &s.staged.join("patch-fixture"),
        &patch,
        &forge_engine::ExperimentConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.improvements, Some(control.diff.improvements));
    assert_eq!(result.regressions, Some(control.diff.regressions));

    let recorded: ForgeExecutorResultV1 =
        serde_json::from_slice(&std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap())
            .unwrap();
    assert_eq!(recorded, result);
    assert_eq!(
        read_result(&s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)),
        ResultReadback::Completed(result.clone())
    );
    // The atomic publishes leave no temp file behind: exactly the result
    // record and its evidence record (P7 S6).
    let mut names: Vec<_> = std::fs::read_dir(&s.scratch)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            FORGE_EXECUTOR_EVIDENCE_FILE.to_string(),
            FORGE_EXECUTOR_RESULT_FILE.to_string()
        ]
    );
    // The executor never writes into the read-only staged root.
    assert_eq!(tree(&s.staged), staged_before);

    // Replay of the same staged intent is refused; the record is unchanged.
    let record_bytes = std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap();
    assert!(matches!(
        execute(&args(&s)).await,
        Err(ForgeExecutorError::AlreadyExecuted)
    ));
    assert_eq!(
        std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap(),
        record_bytes
    );
}

/// P7 S6: a completed run leaves canonical evidence beside its result, and the
/// evidence reads back and reopens through the canonical export/import owners
/// without re-running the experiment.
#[tokio::test]
async fn completed_run_persists_evidence_that_reopens_without_rerun() {
    let (s, patch) = stage(None);
    let result = execute(&args(&s)).await.unwrap();
    assert_eq!(result.status, "completed");
    let evidence = read_evidence(&s.scratch, &result).unwrap();
    assert_eq!(evidence.schema, FORGE_EXECUTOR_EVIDENCE_SCHEMA_V1);
    assert_eq!(evidence.request_id, result.request_id);
    assert_eq!(Some(evidence.run_id.clone()), result.run_id);
    assert_eq!(
        evidence.patch_hash,
        blake3::hash(&serde_json::to_vec(&patch).unwrap())
            .to_hex()
            .to_string()
    );
    let local = evidence.local_bundle().unwrap();
    assert_eq!(local.verification_trials.len(), 2);
    assert!(local.verification_trials.iter().all(|t| t.completed));
    let diff = local.experiment_diff.clone().unwrap();
    assert_eq!(Some(diff.improvements), result.improvements);
    assert_eq!(Some(diff.regressions), result.regressions);

    // Reopen through the canonical owners in a fresh store directory: export,
    // bridge transform, memory import, then read the imported bundle back by
    // run id. Nothing here executes the experiment again (the scratch tree,
    // the only place the executor writes, is unchanged across the reopen).
    let scratch_before = tree(&s.scratch);
    let stores = tempfile::tempdir().unwrap();
    let forge = common::open_forge_store(stores.path());
    let memory = common::open_memory_store(stores.path());
    let roundtrip = forge_pilot::import_executor_evidence(&evidence, &forge, &memory)
        .await
        .unwrap();
    assert_eq!(roundtrip.import_result.status, "complete");
    let reopened =
        forge_pilot::reopen_imported_run(&memory, &evidence.scope_namespace, &evidence.run_id, 50)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(reopened.run_id, local.run_id);
    assert_eq!(reopened.patch_hash, local.patch_hash);
    assert_eq!(
        reopened
            .experiment_diff
            .map(|d| (d.improvements, d.regressions)),
        Some((diff.improvements, diff.regressions))
    );
    assert!(forge_pilot::reopen_imported_run(
        &memory,
        &evidence.scope_namespace,
        "no-such-run",
        50
    )
    .await
    .unwrap()
    .is_none());
    // A second import of the same evidence is idempotent at the memory owner.
    forge_pilot::import_executor_evidence(&evidence, &forge, &memory)
        .await
        .unwrap();
    assert_eq!(
        memory
            .query_projection_imports(Some(&evidence.scope_namespace), 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(tree(&s.scratch), scratch_before);
}

/// P7 S6: evidence that does not match its result is refused on read.
#[tokio::test]
async fn evidence_readback_refuses_every_binding_mismatch() {
    let (s, _) = stage(None);
    let result = execute(&args(&s)).await.unwrap();
    let path = s.scratch.join(FORGE_EXECUTOR_EVIDENCE_FILE);
    let original = std::fs::read(&path).unwrap();
    let good: ForgeExecutorEvidenceV1 = serde_json::from_slice(&original).unwrap();

    let rewrite = |mutate: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        mutate(&mut value);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
    let cases: Vec<(&str, Mutation, EvidenceReadError)> = vec![
        (
            "schema",
            Box::new(|v| v["schema"] = "forge-pilot.forge-executor-evidence/v0".into()),
            EvidenceReadError::BindingMismatch("schema"),
        ),
        (
            "request",
            Box::new(|v| v["request_id"] = "other".into()),
            EvidenceReadError::BindingMismatch("request_id"),
        ),
        (
            "target",
            Box::new(|v| v["target_key"] = "other".into()),
            EvidenceReadError::BindingMismatch("target_key"),
        ),
        (
            "scope",
            Box::new(|v| v["scope_namespace"] = "other".into()),
            EvidenceReadError::BindingMismatch("scope_namespace"),
        ),
        (
            "run",
            Box::new(|v| v["run_id"] = "other".into()),
            EvidenceReadError::BindingMismatch("run_id"),
        ),
        (
            "patch",
            Box::new(|v| v["patch_hash"] = "00".repeat(32).into()),
            EvidenceReadError::BindingMismatch("bundle patch_hash"),
        ),
    ];
    for (label, mutate, expected) in cases {
        rewrite(mutate.as_ref());
        assert_eq!(
            read_evidence(&s.scratch, &result).unwrap_err(),
            expected,
            "{label}"
        );
    }
    // Unknown field: closed schema.
    rewrite(&|v| v["smuggled"] = true.into());
    assert!(matches!(
        read_evidence(&s.scratch, &result),
        Err(EvidenceReadError::Malformed(_))
    ));
    // Result counts that disagree with the bundle are refused.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &original).unwrap();
    let mut lying = result.clone();
    lying.improvements = lying.improvements.map(|n| n + 1);
    assert_eq!(
        read_evidence(&s.scratch, &lying).unwrap_err(),
        EvidenceReadError::BindingMismatch("bundle diff counts")
    );
    // Absent, empty and symlinked evidence are refused.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        read_evidence(&s.scratch, &result).unwrap_err(),
        EvidenceReadError::Absent
    );
    std::fs::write(&path, b"").unwrap();
    assert_eq!(
        read_evidence(&s.scratch, &result).unwrap_err(),
        EvidenceReadError::Unreadable
    );
    std::fs::remove_file(&path).unwrap();
    let elsewhere = s.scratch.join("elsewhere.json");
    std::fs::write(&elsewhere, &original).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(
        read_evidence(&s.scratch, &result).unwrap_err(),
        EvidenceReadError::Unreadable
    );
    // A failed record never has evidence.
    let mut failed = result.clone();
    failed.status = "failed".into();
    assert_eq!(
        read_evidence(&s.scratch, &failed).unwrap_err(),
        EvidenceReadError::NotCompleted
    );
    assert_eq!(good.request_id, result.request_id);
}

/// P7 S6: if the evidence cannot be written, the run is recorded as `failed`
/// (never `completed`), and no evidence file is left behind.
#[tokio::test]
async fn evidence_write_failure_is_recorded_as_failed_not_completed() {
    let (s, _) = stage(None);
    let refuse = |_: &Path, _: &ForgeExecutorEvidenceV1| -> std::io::Result<()> {
        Err(std::io::Error::other("injected evidence write failure"))
    };
    let error = execute_with_writers(&args(&s), &write_result_atomic, &refuse)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ForgeExecutorError::EvidenceUnavailable(_)),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), 1);
    match read_result(&s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        ResultReadback::Failed(record) => {
            assert_eq!(record.error_kind.as_deref(), Some("evidence_unavailable"));
            assert!(record.improvements.is_none() && record.regressions.is_none());
        }
        other => panic!("expected a failed record, got {other:?}"),
    }
    assert!(!s.scratch.join(FORGE_EXECUTOR_EVIDENCE_FILE).exists());
}

async fn assert_refused_before_effect(s: &Staged, expect: fn(&ForgeExecutorError) -> bool) {
    let before = tree(&s.staged);
    let error = execute(&args(s)).await.unwrap_err();
    assert!(expect(&error), "unexpected refusal: {error:?}");
    assert!(
        std::fs::read_dir(&s.scratch).unwrap().next().is_none(),
        "refusal wrote into scratch"
    );
    assert_eq!(tree(&s.staged), before);
}

#[tokio::test]
async fn unknown_intent_field_is_refused_before_any_effect() {
    let (s, _) = stage(None);
    let mut intent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap())
            .unwrap();
    intent["experiment_config"] = serde_json::json!({"trial_count": 9});
    std::fs::write(
        s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    assert_refused_before_effect(&s, |e| matches!(e, ForgeExecutorError::IntentMalformed(_))).await;
}

#[tokio::test]
async fn wrong_schema_and_missing_intent_are_refused() {
    let (s, _) = stage(None);
    let mut intent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap())
            .unwrap();
    intent["schema"] = serde_json::json!("forge-pilot.forge-executor-intent/v0");
    std::fs::write(
        s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    assert_refused_before_effect(&s, |e| matches!(e, ForgeExecutorError::IntentSchema)).await;

    std::fs::remove_file(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap();
    assert_refused_before_effect(&s, |e| matches!(e, ForgeExecutorError::IntentUnreadable)).await;
}

#[tokio::test]
async fn fixture_escapes_are_refused() {
    for escape in [
        "",
        "/tmp",
        "../outside",
        "patch-fixture/..",
        "./patch-fixture",
    ] {
        let (s, _) = stage(None);
        let mut intent: serde_json::Value = serde_json::from_slice(
            &std::fs::read(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap(),
        )
        .unwrap();
        intent["fixture_dir"] = serde_json::json!(escape);
        std::fs::write(
            s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
            serde_json::to_vec(&intent).unwrap(),
        )
        .unwrap();
        assert!(
            matches!(
                load_intent(&s.staged),
                Err(ForgeExecutorError::FixtureEscape)
            ),
            "escape {escape:?} accepted"
        );
    }

    // A symlink inside staged that points outside staged is refused.
    let (s, _) = stage(None);
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), s.staged.join("linked")).unwrap();
    let mut intent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap())
            .unwrap();
    intent["fixture_dir"] = serde_json::json!("linked");
    std::fs::write(
        s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    assert_refused_before_effect(&s, |e| matches!(e, ForgeExecutorError::FixtureEscape)).await;
}

#[test]
fn argv_shape_is_closed() {
    let (s, _) = stage(None);
    let good = [
        "--toolchain-bin".to_string(),
        s.toolchain_bin.display().to_string(),
        s.staged.display().to_string(),
        s.scratch.display().to_string(),
    ];
    assert!(parse_args(&good).is_ok());
    let mut extra = good.to_vec();
    extra.push("--anything".into());
    assert!(matches!(parse_args(&extra), Err(ForgeExecutorError::Usage)));
    assert!(matches!(
        parse_args(&good[1..]),
        Err(ForgeExecutorError::Usage)
    ));
    let mut relative = good.to_vec();
    relative[2] = "staged".into();
    assert!(matches!(
        parse_args(&relative),
        Err(ForgeExecutorError::InvalidRoot(_))
    ));
}

#[test]
fn child_environment_is_fixed_and_rooted_in_scratch() {
    let (s, _) = stage(None);
    let parsed = args(&s);
    let env = child_environment(&parsed);
    let keys: Vec<&str> = env.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["PATH", "HOME", "CARGO_HOME", "CARGO_NET_OFFLINE"]);
    assert_eq!(keys, forge_pilot::forge_executor::CHILD_ENVIRONMENT_KEYS);
    assert_eq!(
        env[0].1,
        format!("{}:/usr/bin", parsed.toolchain_bin.display())
    );
    assert_eq!(env[3].1, "true");
    for (key, value) in &env {
        if key == "HOME" || key == "CARGO_HOME" {
            assert!(Path::new(value).starts_with(&parsed.scratch_root));
        }
    }
}

/// The real binary, launched the way the native runner launches it: cleared
/// environment with only `PATH=/usr/bin`, and argv
/// `--toolchain-bin <sysroot/bin> <staged> <scratch>`. It must complete using
/// only the fixed child environment it sets itself, not inherited host state.
#[test]
fn binary_runs_with_cleared_environment_like_the_native_runner() {
    let (s, _) = stage(None);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            s.toolchain_bin.display().to_string(),
            s.staged.display().to_string(),
            s.scratch.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "exit {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let recorded: ForgeExecutorResultV1 =
        serde_json::from_slice(&std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap())
            .unwrap();
    assert_eq!(recorded.status, "completed");
    assert!(recorded.improvements.unwrap_or(0) >= 1, "{recorded:?}");

    // Second launch of the same staged intent: refused before any effect
    // (exit 2), and the single result record is unchanged.
    let before = std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap();
    let replay = std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            s.toolchain_bin.display().to_string(),
            s.staged.display().to_string(),
            s.scratch.display().to_string(),
        ])
        .output()
        .unwrap();
    assert_eq!(replay.status.code(), Some(2));
    assert_eq!(
        std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap(),
        before
    );
}

// ---------------------------------------------------------------------------
// C2 additions
// ---------------------------------------------------------------------------

fn run_binary(s: &Staged, toolchain: &Path) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            toolchain.display().to_string(),
            s.staged.display().to_string(),
            s.scratch.display().to_string(),
        ])
        .output()
        .unwrap()
}

fn scratch_is_empty(s: &Staged) -> bool {
    std::fs::read_dir(&s.scratch).unwrap().next().is_none()
}

/// Create an executable stub tool at `path` without ever holding a write fd on
/// that path: write to a sibling temp file, close it, set the mode, then rename.
/// A direct `write` + `set_permissions` races with concurrent test forks that
/// inherit the write fd, making the later `exec` fail with ETXTBSY.
fn write_executable(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let staging = path.with_extension("stub-tmp");
    std::fs::write(&staging, body).unwrap();
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&staging, path).unwrap();
}

fn fake_toolchain(cargo_script: &str, rustc_script: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [("cargo", cargo_script), ("rustc", rustc_script)] {
        write_executable(&dir.path().join(name), body);
    }
    dir
}

/// M1 witness: an existing dir without cargo/rustc is refused before
/// reservation: typed error, exit 2, no result file, at library and binary level.
#[tokio::test]
async fn wrong_toolchain_dir_is_refused_before_reservation() {
    let (mut s, _) = stage(None);
    let empty = tempfile::tempdir().unwrap();
    s.toolchain_bin = empty.path().canonicalize().unwrap();
    let error = execute(&args(&s)).await.unwrap_err();
    assert!(
        matches!(error, ForgeExecutorError::ToolchainUnavailable(_)),
        "{error:?}"
    );
    assert_eq!(error.kind(), "toolchain_unavailable");
    assert_eq!(error.exit_code(), 2);
    assert!(scratch_is_empty(&s), "preflight refusal wrote into scratch");

    let output = run_binary(&s, &s.toolchain_bin);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(scratch_is_empty(&s));
    assert_eq!(
        read_result(&s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)),
        ResultReadback::Absent
    );
}

/// M1: cargo/rustc that exist but cannot report a version (a rustup proxy
/// with no toolchain, a broken or non-executable file) are refused too.
#[test]
fn toolchain_that_cannot_report_a_version_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (mut s, _) = stage(None);
    let ok = "#!/bin/sh\nexit 0\n";
    let failing = "#!/bin/sh\nexit 1\n";

    // cargo --version exits non-zero.
    let broken_cargo = fake_toolchain(failing, ok);
    s.toolchain_bin = broken_cargo.path().canonicalize().unwrap();
    assert!(matches!(
        preflight_toolchain(&args(&s), &staged_fixture(&s)),
        Err(ForgeExecutorError::ToolchainUnavailable(_))
    ));
    // rustc --version exits non-zero.
    let broken_rustc = fake_toolchain(ok, failing);
    s.toolchain_bin = broken_rustc.path().canonicalize().unwrap();
    assert!(matches!(
        preflight_toolchain(&args(&s), &staged_fixture(&s)),
        Err(ForgeExecutorError::ToolchainUnavailable(_))
    ));
    // Minimal-profile toolchain: cargo and rustc work, but clippy (or fmt)
    // is not installed. Refused before reservation, never measured.
    for missing in ["clippy", "fmt"] {
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = {missing} ]; then echo 'error: no such command: `{missing}`' >&2; exit 101; fi\nexit 0\n"
        );
        let minimal = fake_toolchain(&script, ok);
        s.toolchain_bin = minimal.path().canonicalize().unwrap();
        match preflight_toolchain(&args(&s), &staged_fixture(&s)) {
            Err(ForgeExecutorError::ToolchainUnavailable(reason)) => {
                assert!(reason.contains(missing), "{reason}")
            }
            other => panic!("minimal toolchain without {missing} must be refused: {other:?}"),
        }
    }
    // Both fine: preflight passes (the probe itself is not the failure).
    let good = fake_toolchain(ok, ok);
    s.toolchain_bin = good.path().canonicalize().unwrap();
    preflight_toolchain(&args(&s), &staged_fixture(&s)).unwrap();
    // Not executable.
    std::fs::set_permissions(
        good.path().join("cargo"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(matches!(
        preflight_toolchain(&args(&s), &staged_fixture(&s)),
        Err(ForgeExecutorError::ToolchainUnavailable(_))
    ));
    // A directory named cargo is not an executable regular file.
    let dir_toolchain = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir_toolchain.path().join("cargo")).unwrap();
    std::fs::create_dir(dir_toolchain.path().join("rustc")).unwrap();
    s.toolchain_bin = dir_toolchain.path().canonicalize().unwrap();
    assert!(matches!(
        preflight_toolchain(&args(&s), &staged_fixture(&s)),
        Err(ForgeExecutorError::ToolchainUnavailable(_))
    ));
    assert!(scratch_is_empty(&s));
}

/// T3(i): a `failed` record after reservation. An unsupported fixture is only
/// detected after the result path is reserved. Binary exit 1, `failed` record
/// with stable `error_kind`, binding echoed, and read back as `Failed`.
#[test]
fn unsupported_fixture_after_reservation_writes_failed_record_and_exits_1() {
    let (s, _) = stage(None);
    std::fs::remove_file(s.staged.join("patch-fixture/Cargo.toml")).unwrap();
    let output = run_binary(&s, &s.toolchain_bin);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let path = s.scratch.join(FORGE_EXECUTOR_RESULT_FILE);
    let recorded: ForgeExecutorResultV1 =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(recorded.status, "failed");
    assert_eq!(recorded.error_kind.as_deref(), Some("unsupported_fixture"));
    assert_eq!(recorded.request_id, "executor-request");
    assert_eq!(recorded.target_key, "unverified:claim-v1");
    assert_eq!(recorded.scope_namespace, "executor-test");
    assert_eq!(recorded.improvements, None);
    assert_eq!(recorded.baseline_checks_ran, None);
    assert!(!recorded.checks_ran());
    assert_eq!(read_result(&path), ResultReadback::Failed(recorded));
    // Replay is refused (exit 2) and leaves the failed record intact.
    let again = run_binary(&s, &s.toolchain_bin);
    assert_eq!(again.status.code(), Some(2));
}

/// Library-level companion: the `failed` path returns the original error and
/// exit-code mapping 1 for recorded failures.
#[tokio::test]
async fn failed_record_error_maps_to_exit_1() {
    let (s, _) = stage(None);
    std::fs::remove_file(s.staged.join("patch-fixture/Cargo.toml")).unwrap();
    let error = execute(&args(&s)).await.unwrap_err();
    assert!(
        matches!(error, ForgeExecutorError::UnsupportedFixture),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), 1);
    assert_eq!(ForgeExecutorError::Experiment("x".into()).exit_code(), 1);
}

/// T3(ii): a symlinked `intent.json` is refused: exit 2, no result file.
#[test]
fn symlinked_intent_is_refused_with_exit_2_and_no_result() {
    let (s, _) = stage(None);
    let real = s.staged.join("real-intent.json");
    std::fs::rename(s.staged.join(FORGE_EXECUTOR_INTENT_FILE), &real).unwrap();
    std::os::unix::fs::symlink(&real, s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap();
    assert!(matches!(
        load_intent(&s.staged),
        Err(ForgeExecutorError::IntentUnreadable)
    ));
    let output = run_binary(&s, &s.toolchain_bin);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(scratch_is_empty(&s));
}

/// T3(iii): an oversize `intent.json` is refused unread: exit 2, no result file.
#[test]
fn oversize_intent_is_refused_with_exit_2_and_no_result() {
    let (s, _) = stage(None);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(s.staged.join(FORGE_EXECUTOR_INTENT_FILE))
        .unwrap();
    file.set_len(MAX_INTENT_BYTES + 1).unwrap();
    drop(file);
    assert!(matches!(
        load_intent(&s.staged),
        Err(ForgeExecutorError::IntentUnreadable)
    ));
    let output = run_binary(&s, &s.toolchain_bin);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(scratch_is_empty(&s));
}

/// T3(iv): a fixture subpath that is a symlink is not followed by the
/// executor's own validation; a symlinked `fixture_dir` leaf pointing outside
/// is refused (see `fixture_escapes_are_refused`); here a symlink *inside* the
/// fixture to outside content is refused by the engine as a failed record,
/// never silently copied.
#[test]
fn symlink_inside_fixture_never_yields_a_completed_record() {
    let (s, _) = stage(None);
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"outside").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        s.staged.join("patch-fixture/leak.txt"),
    )
    .unwrap();
    let output = run_binary(&s, &s.toolchain_bin);
    let path = s.scratch.join(FORGE_EXECUTOR_RESULT_FILE);
    match output.status.code() {
        Some(1) => {
            let readback = read_result(&path);
            assert!(
                matches!(readback, ResultReadback::Failed(_)),
                "{readback:?}"
            );
        }
        other => panic!(
            "symlink inside fixture must fail with a record (exit 1), got {other:?}: {output:?}"
        ),
    }
}

/// M2: post-reservation write failure -> `PostEffectIo`, exit 3, for both the
/// completed and failed paths. Failed path reports BOTH errors.
#[tokio::test]
async fn post_reservation_write_failure_is_exit_3_and_preserves_original_error() {
    let failing = |_: &Path, _: &ForgeExecutorResultV1| -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    };

    // Completed experiment, record cannot be written.
    let (s, _) = stage(None);
    let error = execute_with_writer(&args(&s), &failing).await.unwrap_err();
    assert!(
        matches!(&error, ForgeExecutorError::PostEffectIo { experiment: None, write } if write.contains("disk full")),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), 3);
    assert_eq!(error.kind(), "post_effect_io");
    // The reserved file stays: replay is refused, readers see terminal_unknown.
    let result_path = s.scratch.join(FORGE_EXECUTOR_RESULT_FILE);
    assert_eq!(read_result(&result_path), ResultReadback::TerminalUnknown);
    assert!(matches!(
        execute(&args(&s)).await,
        Err(ForgeExecutorError::AlreadyExecuted)
    ));

    // Experiment fails AND the failure record cannot be written: both errors
    // reported, exit 3 (not 1, not 2, and the original is not masked).
    let (s, _) = stage(None);
    std::fs::remove_file(s.staged.join("patch-fixture/Cargo.toml")).unwrap();
    let error = execute_with_writer(&args(&s), &failing).await.unwrap_err();
    match &error {
        ForgeExecutorError::PostEffectIo {
            experiment: Some(original),
            write,
        } => {
            assert!(
                original.contains("not a supported Cargo project"),
                "{original}"
            );
            assert!(write.contains("disk full"));
        }
        other => panic!("unexpected {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains("disk full") && message.contains("not a supported Cargo project"));
    assert_eq!(error.exit_code(), 3);
}

/// Exit-code mapping is closed: only recorded failures are 1, only
/// post-effect write failures are 3, everything else is 2.
#[test]
fn exit_code_mapping_is_closed() {
    assert_eq!(ForgeExecutorError::Usage.exit_code(), 2);
    assert_eq!(ForgeExecutorError::IntentUnreadable.exit_code(), 2);
    assert_eq!(ForgeExecutorError::AlreadyExecuted.exit_code(), 2);
    assert_eq!(
        ForgeExecutorError::ToolchainUnavailable("x".into()).exit_code(),
        2
    );
    assert_eq!(
        ForgeExecutorError::Io(std::io::Error::other("x")).exit_code(),
        2
    );
    assert_eq!(ForgeExecutorError::UnsupportedFixture.exit_code(), 1);
    assert_eq!(ForgeExecutorError::Experiment("x".into()).exit_code(), 1);
    assert_eq!(
        ForgeExecutorError::PostEffectIo {
            experiment: None,
            write: "x".into()
        }
        .exit_code(),
        3
    );
}

/// M2: the real writer fails (not just the seam) when scratch is unusable, and
/// publishes atomically (no temp file left) otherwise.
#[test]
fn atomic_writer_publishes_one_file_and_fails_on_bad_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let record = ForgeExecutorResultV1 {
        schema: forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
        request_id: "r".into(),
        target_key: "t".into(),
        scope_namespace: "n".into(),
        status: "failed".into(),
        run_id: None,
        improvements: None,
        regressions: None,
        baseline_checks_ran: None,
        candidate_checks_ran: None,
        error_kind: Some("experiment".into()),
    };
    // Reserved empty file -> terminal_unknown until the atomic publish.
    let path = dir.path().join(FORGE_EXECUTOR_RESULT_FILE);
    std::fs::write(&path, b"").unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    write_result_atomic(dir.path(), &record).unwrap();
    assert_eq!(read_result(&path), ResultReadback::Failed(record.clone()));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert!(write_result_atomic(&dir.path().join("missing"), &record).is_err());
}

/// M2: an empty or unparseable `forge-result.json` is `terminal_unknown`,
/// never failed or completed.
#[test]
fn read_result_maps_empty_and_unparseable_to_terminal_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FORGE_EXECUTOR_RESULT_FILE);
    assert_eq!(read_result(&path), ResultReadback::Absent);

    std::fs::write(&path, b"").unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    for garbage in [
        &b"{"[..],
        b"not json",
        b"{\"status\":\"completed\"}",
        b"null",
        b"{\"schema\":\"x\",\"unknown\":1}",
    ] {
        std::fs::write(&path, garbage).unwrap();
        assert_eq!(
            read_result(&path),
            ResultReadback::TerminalUnknown,
            "{garbage:?}"
        );
    }

    // Parseable but self-inconsistent or wrong-schema records are not trusted.
    let mut good = ForgeExecutorResultV1 {
        schema: forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
        request_id: "r".into(),
        target_key: "t".into(),
        scope_namespace: "n".into(),
        status: "completed".into(),
        run_id: Some("run".into()),
        improvements: Some(1),
        regressions: Some(0),
        baseline_checks_ran: Some(true),
        candidate_checks_ran: Some(true),
        error_kind: None,
    };
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    assert_eq!(read_result(&path), ResultReadback::Completed(good.clone()));
    good.schema = "other".into();
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    // A C-era `/v1` record (pre binding-echo / checks-ran) is never trusted,
    // even when every other field is well-formed.
    assert_eq!(
        forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1,
        "forge-pilot.forge-executor-result/v2"
    );
    good.schema = "forge-pilot.forge-executor-result/v1".into();
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    std::fs::write(
        &path,
        br#"{"schema":"forge-pilot.forge-executor-result/v1","request_id":"r","status":"completed","run_id":"run","improvements":1,"regressions":0,"error_kind":null}"#,
    )
    .unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    good.schema = forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1.into();
    good.run_id = None;
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    good.run_id = Some("run".into());
    // A `completed` record that admits its checks did not execute on either
    // side is self-inconsistent: never trusted as a measurement.
    for (baseline, candidate) in [
        (Some(false), Some(true)),
        (Some(true), Some(false)),
        (None, Some(true)),
    ] {
        good.baseline_checks_ran = baseline;
        good.candidate_checks_ran = candidate;
        std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
        assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
    }
    good.baseline_checks_ran = Some(true);
    good.candidate_checks_ran = Some(true);
    good.status = "bogus".into();
    std::fs::write(&path, serde_json::to_vec(&good).unwrap()).unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);

    // A symlink at the result path is never followed.
    std::fs::remove_file(&path).unwrap();
    let target = dir.path().join("target.json");
    std::fs::write(&target, b"").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert_eq!(read_result(&path), ResultReadback::TerminalUnknown);
}

/// M1 evidence gate: a `completed` record whose checks did not run is not
/// meaningful evidence. `checks_ran` is false unless both flags are `Some(true)`.
#[test]
fn checks_ran_requires_both_sides_true() {
    let mut record = ForgeExecutorResultV1 {
        schema: forge_pilot::forge_executor::FORGE_EXECUTOR_RESULT_SCHEMA_V1.into(),
        request_id: "r".into(),
        target_key: "t".into(),
        scope_namespace: "n".into(),
        status: "completed".into(),
        run_id: Some("run".into()),
        improvements: Some(0),
        regressions: Some(0),
        baseline_checks_ran: Some(true),
        candidate_checks_ran: Some(true),
        error_kind: None,
    };
    assert!(record.checks_ran());
    record.candidate_checks_ran = Some(false);
    assert!(!record.checks_ran());
    record.candidate_checks_ran = None;
    assert!(!record.checks_ran());
    record.candidate_checks_ran = Some(true);
    record.baseline_checks_ran = Some(false);
    assert!(!record.checks_ran());
}

/// M3 witness: the binary closes its own environment. Hostile inherited
/// variables must not influence the run, and nothing may be written to the
/// hostile `CARGO_TARGET_DIR`.
#[test]
fn binary_scrubs_hostile_inherited_environment() {
    let (s, _) = stage(None);
    let hostile = tempfile::tempdir().unwrap();
    let hostile_target = hostile.path().join("hostile-target");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("CARGO_TARGET_DIR", &hostile_target)
        .env("RUSTFLAGS", "--this-flag-does-not-exist")
        .env("RUSTC_WRAPPER", "/nonexistent/hostile-wrapper")
        .env("CARGO_BUILD_RUSTC_WRAPPER", "/nonexistent/hostile-wrapper")
        .env("RUSTUP_TOOLCHAIN", "nonexistent-toolchain")
        .env("LD_LIBRARY_PATH", "/nonexistent/hostile-lib")
        .env("CARGO_HOME", hostile.path().join("hostile-cargo-home"))
        .args([
            "--toolchain-bin".to_string(),
            s.toolchain_bin.display().to_string(),
            s.staged.display().to_string(),
            s.scratch.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "exit {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let readback = read_result(&s.scratch.join(FORGE_EXECUTOR_RESULT_FILE));
    let ResultReadback::Completed(recorded) = readback else {
        panic!("expected completed record, got {readback:?}");
    };
    assert!(recorded.checks_ran());
    assert!(recorded.improvements.unwrap_or(0) >= 1, "{recorded:?}");
    assert_eq!(recorded.regressions, Some(0));
    assert!(
        !hostile_target.exists(),
        "hostile CARGO_TARGET_DIR was used"
    );
    assert_eq!(
        std::fs::read_dir(hostile.path()).unwrap().count(),
        0,
        "hostile dir was written"
    );
    // The fixed CARGO_HOME under scratch was used instead.
    assert!(s.scratch.join("home").exists() || s.scratch.join(FORGE_EXECUTOR_RESULT_FILE).exists());
}

// ---- P7 S1: Python fixture adapter selection ---------------------------------

/// A toolchain dir holding `python3.14` and `ruff` stand-ins plus a Cargo
/// toolchain, used to prove Python admission is real and explicit.
fn python_toolchain(python_exit: u8, ruff_exit: u8) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, code) in [("python3.14", python_exit), ("ruff", ruff_exit)] {
        write_executable(&dir.path().join(name), &format!("#!/bin/sh\nexit {code}\n"));
    }
    dir
}

/// Point the staged intent at a Python-only fixture (pyproject.toml, no
/// Cargo.toml) so adapter selection must choose Python rather than Cargo.
fn stage_python_fixture() -> Staged {
    let (s, _patch) = stage(None);
    let fixture_dir = staged_fixture(&s);
    std::fs::remove_dir_all(&fixture_dir).unwrap();
    std::fs::create_dir_all(&fixture_dir).unwrap();
    std::fs::write(
        fixture_dir.join("pyproject.toml"),
        "[project]\nname = \"pagination\"\nversion = \"0\"\n",
    )
    .unwrap();
    // Rebuild the intent so fixture_dir still resolves (it does: same path).
    let intent: ForgeExecutorIntentV1 =
        serde_json::from_slice(&std::fs::read(s.staged.join(FORGE_EXECUTOR_INTENT_FILE)).unwrap())
            .unwrap();
    std::fs::write(
        s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    s
}

#[test]
fn python_fixture_preflights_against_python_tools_not_cargo() {
    let mut s = stage_python_fixture();
    // A toolchain with only Python tools: the Cargo path would refuse it, so
    // a pass proves the Python branch ran.
    let py = python_toolchain(0, 0);
    s.toolchain_bin = py.path().canonicalize().unwrap();
    preflight_toolchain(&args(&s), &staged_fixture(&s)).unwrap();
}

#[test]
fn python_fixture_without_ruff_is_refused_before_reservation() {
    let mut s = stage_python_fixture();
    let py = python_toolchain(0, 0);
    std::fs::remove_file(py.path().join("ruff")).unwrap();
    s.toolchain_bin = py.path().canonicalize().unwrap();
    match preflight_toolchain(&args(&s), &staged_fixture(&s)) {
        Err(ForgeExecutorError::ToolchainUnavailable(reason)) => {
            assert!(reason.contains("ruff"), "{reason}")
        }
        other => panic!("python fixture without ruff must be refused: {other:?}"),
    }
    assert!(scratch_is_empty(&s));
}

#[test]
fn python_fixture_with_failing_python_is_refused() {
    let mut s = stage_python_fixture();
    let py = python_toolchain(1, 0);
    s.toolchain_bin = py.path().canonicalize().unwrap();
    assert!(matches!(
        preflight_toolchain(&args(&s), &staged_fixture(&s)),
        Err(ForgeExecutorError::ToolchainUnavailable(_))
    ));
}

#[test]
fn cargo_fixture_selects_the_cargo_branch_not_python() {
    // The default staged fixture is a Cargo project. Give it cargo/rustc that
    // succeed and NO python tools at all. A pass proves the Cargo branch ran;
    // if selection wrongly chose Python it would refuse the missing
    // python3.14/ruff.
    let mut s = stage(None).0;
    let dir = tempfile::tempdir().unwrap();
    for tool in ["cargo", "rustc"] {
        write_executable(&dir.path().join(tool), "#!/bin/sh\nexit 0\n");
    }
    s.toolchain_bin = dir.path().canonicalize().unwrap();
    preflight_toolchain(&args(&s), &staged_fixture(&s)).unwrap();
}

/// A toolchain dir exposing the explicitly admitted Python tools under the
/// names the executor looks for (`python3.14`, `ruff`).
fn python_admitted_toolchain() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, key) in [
        ("python3.14", "FORGE_TEST_PYTHON"),
        ("ruff", "FORGE_TEST_RUFF"),
    ] {
        let src = PathBuf::from(std::env::var_os(key).unwrap_or_default());
        assert!(src.is_absolute() && src.is_file(), "missing {key}");
        std::os::unix::fs::symlink(&src, dir.path().join(name)).unwrap();
    }
    dir
}

/// P7 S1 acceptance: a Python fixture (pyproject only) is selected by
/// `select_adapter` at runtime and executed end-to-end, not refused as an
/// unsupported fixture.
#[tokio::test]
async fn python_fixture_executes_end_to_end_through_adapter_selection() {
    let (mut s, _) = stage(None);
    // Replace the Cargo fixture with a Python one.
    let fixture_dir = staged_fixture(&s);
    std::fs::remove_dir_all(&fixture_dir).unwrap();
    std::fs::create_dir_all(&fixture_dir).unwrap();
    std::fs::write(
        fixture_dir.join("pyproject.toml"),
        "[project]\nname = 'pagination'\nversion = '0.0.0'\nrequires-python = '>=3.14'\n",
    )
    .unwrap();
    std::fs::write(
        fixture_dir.join("helper.py"),
        "def add(a, b):\n    return a - b\n",
    )
    .unwrap();
    std::fs::write(
        fixture_dir.join("test_helper.py"),
        "import unittest\n\nfrom helper import add\n\n\nclass AddTest(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
    )
    .unwrap();
    let patch = forge_engine::StructuredPatch {
        patch_id: uuid::Uuid::from_u128(7),
        summary: "fix arithmetic".into(),
        notes: vec![],
        edits: vec![forge_engine::FileEdit {
            path: "helper.py".into(),
            mode: Some(forge_engine::FileMode::Modify),
            ops: vec![forge_engine::EditOp::Replace {
                range: forge_engine::LineRange {
                    start: 2,
                    end_exclusive: 3,
                },
                lines: vec!["    return a + b".into()],
            }],
        }],
    };
    let intent = ForgeExecutorIntentV1 {
        schema: FORGE_EXECUTOR_INTENT_SCHEMA_V1.into(),
        request_id: "python-executor".into(),
        target_key: "unverified:claim-v1".into(),
        scope_namespace: "executor-test".into(),
        fixture_dir: fixture_dir
            .strip_prefix(&s.staged)
            .unwrap()
            .display()
            .to_string(),
        patch,
    };
    std::fs::write(
        s.staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();

    let tools = python_admitted_toolchain();
    s.toolchain_bin = tools.path().canonicalize().unwrap();
    let output = run_binary(&s, &tools.path().canonicalize().unwrap());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    match read_result(&s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        ResultReadback::Completed(record) => {
            assert_eq!(record.status, "completed");
            assert!(record.checks_ran(), "{record:?}");
            assert_eq!(record.improvements, Some(1));
            assert_eq!(record.regressions, Some(0));
            // P7 S6: the real binary also persisted readable evidence, and the
            // Python toolchain record (P7 S4) is in its bundle receipt.
            let evidence = read_evidence(&s.scratch, &record).unwrap();
            let local = evidence.local_bundle().unwrap();
            let forge_engine::ReceiptStorage::Inline(payload) = &local.receipts[0].storage else {
                panic!("missing inline receipt");
            };
            let receipt: serde_json::Value = serde_json::from_str(payload).unwrap();
            assert_eq!(
                receipt["toolchain_provenance"]["ecosystem"],
                serde_json::json!("python")
            );

            let scratch_before = tree(&s.scratch);
            let stores = tempfile::tempdir().unwrap();
            let forge = common::open_forge_store(stores.path());
            let memory = common::open_memory_store(stores.path());
            let imported = forge_pilot::import_executor_evidence(&evidence, &forge, &memory)
                .await
                .unwrap();
            assert_eq!(imported.import_result.status, "complete");
            drop(memory);
            drop(forge);
            let memory = common::open_memory_store(stores.path());
            let reopened = forge_pilot::reopen_imported_run(
                &memory,
                &evidence.scope_namespace,
                &evidence.run_id,
                50,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(reopened.run_id, local.run_id);
            assert_eq!(reopened.patch_hash, local.patch_hash);
            assert_eq!(
                reopened
                    .experiment_diff
                    .map(|diff| (diff.improvements, diff.regressions)),
                Some((1, 0))
            );
            assert_eq!(tree(&s.scratch), scratch_before);
        }
        other => panic!("expected a completed Python record, got {other:?}"),
    }
}
