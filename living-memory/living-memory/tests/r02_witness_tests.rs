//! R02 negative-witness tests for the paired execution ingress.
//!
//! Each test drives the real `PairedExperimentRunner` over the real
//! `HostBackend`. The backend wrapper only counts dispatch and, in one test,
//! substitutes the process run for a single command (fault injection, the same
//! technique `rsi_contract_tests` uses for the timeout witness).
use async_trait::async_trait;
use forge_engine::{
    CacheMode, CargoAdapter, CommandOutput, EditOp, EffectKind, ExecutionBackend,
    ExecutionBackendKind, ExperimentConfig, ExperimentMode, FileEdit, FileMode, ForgeConfig,
    ForgeError, ForgeResult, HostBackend, LineRange, LogBundle, PairedExperimentRunner,
    StructuredPatch, Workspace,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn fixture() -> (tempfile::TempDir, StructuredPatch) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"r02-witness-fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 3), 5);\n    }\n}\n",
    )
    .unwrap();
    let patch = StructuredPatch {
        patch_id: uuid::Uuid::from_u128(2),
        summary: "fix arithmetic".into(),
        edits: vec![FileEdit {
            path: PathBuf::from("src/lib.rs"),
            ops: vec![EditOp::Replace {
                range: LineRange {
                    start: 2,
                    end_exclusive: 3,
                },
                lines: vec!["    a + b".into()],
            }],
            mode: Some(FileMode::Modify),
        }],
        notes: Vec::new(),
    };
    (dir, patch)
}

fn config() -> ForgeConfig {
    ForgeConfig {
        execution_backend_preference: "host".into(),
        container: forge_engine::config::ContainerConfig {
            command_timeout_secs: 20,
            ..Default::default()
        },
        ..ForgeConfig::default()
    }
}

/// Real host backend with dispatch counters and an optional one-command
/// substitution (1-based command number) that exits non-zero.
struct CountedHost {
    host: HostBackend,
    prepared: AtomicUsize,
    commands: AtomicUsize,
    fail_command_at: Option<usize>,
}

impl CountedHost {
    fn new(cfg: &ForgeConfig) -> Self {
        Self {
            host: HostBackend::new(cfg),
            prepared: AtomicUsize::new(0),
            commands: AtomicUsize::new(0),
            fail_command_at: None,
        }
    }
}

#[async_trait]
impl ExecutionBackend for CountedHost {
    fn kind(&self) -> ExecutionBackendKind {
        self.host.kind()
    }
    async fn prepare_workspace(&self, fixture: &Path) -> ForgeResult<Workspace> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        self.host.prepare_workspace(fixture).await
    }
    async fn run_command(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout: u64,
    ) -> ForgeResult<CommandOutput> {
        let attempt = self.commands.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_command_at == Some(attempt) {
            return self
                .host
                .run_command(workspace, "sh", &["-c", "exit 1"], &[], timeout)
                .await;
        }
        self.host
            .run_command(workspace, program, args, env, timeout)
            .await
    }
    async fn collect_logs(
        &self,
        fmt: &CommandOutput,
        clippy: &CommandOutput,
        test: &CommandOutput,
    ) -> ForgeResult<LogBundle> {
        self.host.collect_logs(fmt, clippy, test).await
    }
}

/// R02-N2: RepeatedPaired on one pair is refused before any dispatch; it must
/// not emit a "repeated" result from a single pair.
#[tokio::test]
async fn repeated_paired_with_single_trial_refuses_before_any_dispatch() {
    let (fixture, patch) = fixture();
    let cfg = config();
    let backend = CountedHost::new(&cfg);
    let runner = PairedExperimentRunner::new(&backend, &CargoAdapter, &cfg);
    let experiment = ExperimentConfig {
        mode: ExperimentMode::RepeatedPaired,
        trial_count: 1,
        ..ExperimentConfig::default()
    };
    let outcome = runner.run(fixture.path(), &patch, &experiment).await;
    assert!(
        matches!(outcome, Err(ForgeError::Config(_))),
        "RepeatedPaired with one pair must be refused, got {outcome:?}"
    );
    assert_eq!(backend.prepared.load(Ordering::SeqCst), 0);
    assert_eq!(backend.commands.load(Ordering::SeqCst), 0);
}

/// R02-N5: cache mode and timing admissibility are never asserted as known /
/// admissible for a real correctness run. Unknown provenance blocks
/// performance claims rather than silently becoming valid.
#[tokio::test]
async fn real_run_records_unknown_cache_mode_and_inadmissible_timing() {
    let (fixture, patch) = fixture();
    let cfg = config();
    let backend = CountedHost::new(&cfg);
    let runner = PairedExperimentRunner::new(&backend, &CargoAdapter, &cfg);
    let result = runner
        .run(fixture.path(), &patch, &ExperimentConfig::default())
        .await
        .unwrap();
    assert_eq!(result.trials.len(), 2);
    for trial in &result.trials {
        assert!(trial.completed);
        assert_eq!(trial.cache_mode, CacheMode::Unknown, "{:?}", trial.side);
        assert!(!trial.timing_admissible, "{:?}", trial.side);
    }
}

/// R02-N4 (check outcomes): a patched side whose check outcome differs across
/// pairs makes the run inconclusive and raises a FlakySignal; it cannot be
/// reported as a comparable replicated result.
#[tokio::test]
async fn check_outcomes_varying_across_pairs_are_inconclusive_with_flaky_signal() {
    let (fixture, patch) = fixture();
    let cfg = config();
    let mut backend = CountedHost::new(&cfg);
    // Side order is B1, P1, B2, P2 with fmt/clippy/test per side, so command 12
    // is the test command of the second patched side.
    backend.fail_command_at = Some(12);
    let runner = PairedExperimentRunner::new(&backend, &CargoAdapter, &cfg);
    let experiment = ExperimentConfig {
        mode: ExperimentMode::RepeatedPaired,
        trial_count: 2,
        ..ExperimentConfig::default()
    };
    let result = runner
        .run(fixture.path(), &patch, &experiment)
        .await
        .unwrap();
    assert_eq!(result.trials.len(), 4);
    assert_eq!(backend.commands.load(Ordering::SeqCst), 12);
    assert!(
        result.trials[1].test_pass,
        "first patched side is the passing control"
    );
    assert!(
        !result.trials[3].test_pass,
        "second patched side carries the injected failure"
    );
    assert!(
        !result.pair_comparability.valid,
        "{:?}",
        result.pair_comparability
    );
    assert!(
        result
            .pair_comparability
            .violations
            .iter()
            .any(|violation| violation == "check outcomes vary across pairs; inconclusive"),
        "{:?}",
        result.pair_comparability.violations
    );
    assert!(
        result
            .diff
            .effects
            .iter()
            .any(|effect| matches!(effect.kind, EffectKind::FlakySignal)),
        "flaky signal missing from {:?}",
        result.diff.effects
    );
    assert!(!result.diff.statistically_meaningful);
}
