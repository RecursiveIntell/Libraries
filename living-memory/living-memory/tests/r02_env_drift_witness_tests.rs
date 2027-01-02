//! R02-N4 witness: environment drift across the pairs of an executed run.
//!
//! This is deliberately a single-test binary. The drift is injected by
//! mutating a process environment variable between pairs, which every test
//! sharing this process would observe; no other test may run concurrently.
use async_trait::async_trait;
use forge_engine::{
    CargoAdapter, CommandOutput, EditOp, ExecutionBackend, ExecutionBackendKind, ExperimentConfig,
    ExperimentMode, FileEdit, FileMode, ForgeConfig, ForgeResult, HostBackend, LineRange,
    LogBundle, PairedExperimentRunner, StructuredPatch, Workspace,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

// Names that start with `RUST_` are on the environment allow-list, so the
// baseline environment fingerprint covers this variable.
const DRIFT_VAR: &str = "RUST_R02_WITNESS_DRIFT";

fn fixture() -> (tempfile::TempDir, StructuredPatch) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"r02-drift-fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 3), 5);\n    }\n}\n",
    )
    .unwrap();
    let patch = StructuredPatch {
        patch_id: uuid::Uuid::from_u128(3),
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

/// Real host backend; at the Nth workspace preparation (1-based) the process
/// environment changes, as an environmental drift between pairs would.
struct DriftingHost {
    host: HostBackend,
    prepared: AtomicUsize,
    drift_at_prepare: Option<usize>,
}

#[async_trait]
impl ExecutionBackend for DriftingHost {
    fn kind(&self) -> ExecutionBackendKind {
        self.host.kind()
    }
    async fn prepare_workspace(&self, fixture: &Path) -> ForgeResult<Workspace> {
        let ordinal = self.prepared.fetch_add(1, Ordering::SeqCst) + 1;
        if self.drift_at_prepare == Some(ordinal) {
            std::env::set_var(DRIFT_VAR, "drifted");
        }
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

#[tokio::test]
async fn baseline_environment_drift_across_pairs_is_not_comparable() {
    std::env::remove_var(DRIFT_VAR);
    let cfg = config();
    let experiment = ExperimentConfig {
        mode: ExperimentMode::RepeatedPaired,
        trial_count: 2,
        ..ExperimentConfig::default()
    };

    // Control: the identical run without drift is comparable, so the failure
    // below is attributable to the drift and nothing else.
    let (fixture_dir, patch) = fixture();
    let control_backend = DriftingHost {
        host: HostBackend::new(&cfg),
        prepared: AtomicUsize::new(0),
        drift_at_prepare: None,
    };
    let control = PairedExperimentRunner::new(&control_backend, &CargoAdapter, &cfg)
        .run(fixture_dir.path(), &patch, &experiment)
        .await
        .unwrap();
    assert!(
        control.pair_comparability.valid,
        "control must be comparable: {:?}",
        control.pair_comparability
    );
    let control_fingerprints: std::collections::BTreeSet<_> = control
        .trials
        .iter()
        .map(|trial| trial.baseline_fingerprint.clone())
        .collect();
    assert_eq!(control_fingerprints.len(), 1);

    // Drift: the environment changes before pair 2 (workspace #3 of 4).
    let (fixture_dir, patch) = fixture();
    let drift_backend = DriftingHost {
        host: HostBackend::new(&cfg),
        prepared: AtomicUsize::new(0),
        drift_at_prepare: Some(3),
    };
    let drifted = PairedExperimentRunner::new(&drift_backend, &CargoAdapter, &cfg)
        .run(fixture_dir.path(), &patch, &experiment)
        .await;
    std::env::remove_var(DRIFT_VAR);
    let drifted = drifted.unwrap();

    assert_eq!(drifted.trials.len(), 4);
    let fingerprints: std::collections::BTreeSet<_> = drifted
        .trials
        .iter()
        .map(|trial| trial.baseline_fingerprint.clone())
        .collect();
    assert_eq!(
        fingerprints.len(),
        2,
        "pairs 1 and 2 must record different baseline fingerprints"
    );
    assert!(
        !drifted.pair_comparability.valid,
        "{:?}",
        drifted.pair_comparability
    );
    assert!(
        drifted
            .pair_comparability
            .violations
            .iter()
            .any(|violation| violation == "baseline environment/provenance fingerprint drift"),
        "{:?}",
        drifted.pair_comparability.violations
    );
}
