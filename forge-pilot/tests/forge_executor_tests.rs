//! R03 Phase C3: Forge executor entry. Library-level tests run the executor
//! outside the native sandbox; that is not an authorized production path, only
//! a behavioral witness of the executor's own closed contract.
mod common;

use std::path::{Path, PathBuf};

use common::write_patch_fixture;
use forge_pilot::forge_executor::{
    child_environment, execute, load_intent, parse_args, ForgeExecutorArgs, ForgeExecutorError,
    ForgeExecutorIntentV1, ForgeExecutorResultV1, FORGE_EXECUTOR_INTENT_FILE,
    FORGE_EXECUTOR_INTENT_SCHEMA_V1, FORGE_EXECUTOR_RESULT_FILE,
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
