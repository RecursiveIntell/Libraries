//! kill -9 canary witness.
//!
//! The parent test enqueues one Write job, spawns THIS test binary as a child
//! process that runs one real `DaemonControllerV1::tick`. The child's effect
//! appends a canary line (generated at test time) to a file and then blocks,
//! so the parent can SIGKILL it while the effect is in flight. After the
//! lease expires the parent runs a second tick; the job must be quarantined as
//! OutcomeUnknown and the effect must NOT run again. Canary count must be 1.
//!
//! Negative control: a canary is generated but never written by any effect;
//! its count must be 0.

use aidens_contracts::{
    CanonicalToolSideEffectClass, DaemonNamespaceV1, JobStateV1, JobV1, PermitGrantV1,
};
use aidens_daemon_kit::{DaemonControllerV1, EffectResultV1, WorkerBudgetV1, WorkerTickV1};
use aidens_permit_kit::PermitPolicyV1;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ROLE_ENV: &str = "KILL9_ROLE";
const ROOT_ENV: &str = "KILL9_ROOT";
const CANARY_ENV: &str = "KILL9_CANARY_FILE";
const TOKEN_ENV: &str = "KILL9_TOKEN";
const TTL_SECONDS: i64 = 2;

const JOB_TOOL: &str = "aidens:kill9-canary:1";
const JOB_ROOT: &str = "/tmp/aidens-worker-kill9";

fn permit() -> PermitPolicyV1 {
    // Unattended work needs a bounded permit; an hour covers this test.
    let mut grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Write,
        JOB_TOOL,
        JOB_ROOT,
        "operator-test",
    );
    grant.expires_at = Some(chrono::Utc::now() + chrono::Duration::hours(1));
    PermitPolicyV1::default().with_grant(grant)
}

fn namespace(root: &Path) -> DaemonNamespaceV1 {
    DaemonControllerV1::namespace(root, "g6-kill9", "daemon-a")
}

/// Canary token unique to this test run (not in any fixture or prompt).
fn run_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("g6-canary-{}-{nanos}", std::process::id())
}

fn count_canary(path: &Path, token: &str) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(token))
        .count()
}

/// Child role: run one tick whose effect records a canary, then block so the
/// parent can kill this process mid-effect. Skipped unless spawned by the
/// parent (the env var is absent during a normal test run).
#[test]
fn kill9_child_role() {
    if std::env::var(ROLE_ENV).ok().as_deref() != Some("child") {
        return;
    }
    let root = PathBuf::from(std::env::var(ROOT_ENV).unwrap());
    let canary = PathBuf::from(std::env::var(CANARY_ENV).unwrap());
    let token = std::env::var(TOKEN_ENV).unwrap();
    let daemon = DaemonControllerV1::open(&root, namespace(&root), "daemon-a").unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 1 };
    let _ = daemon.tick("daemon-a", TTL_SECONDS, &permit(), &mut budget, &mut |_| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&canary)
            .unwrap();
        writeln!(file, "{token}").unwrap();
        file.sync_all().unwrap();
        // Block mid-effect; the parent will SIGKILL us here.
        std::thread::sleep(Duration::from_secs(120));
        EffectResultV1::Succeeded
    });
}

#[test]
fn kill9_mid_effect_does_not_reexecute_effect() {
    let root = std::env::temp_dir().join(format!("aidens-worker-kill9-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let canary = root.join("canary.log");
    std::fs::create_dir_all(&root).unwrap();
    let token = run_token();

    let ns = namespace(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    let job = daemon
        .enqueue_job(
            JobV1::new(
                ns.namespace_id.clone(),
                "job:kill9-write",
                "manual",
                serde_json::json!({"write": "canary"}),
                CanonicalToolSideEffectClass::Write,
                None,
                None,
            )
            .with_effect_scope(JOB_TOOL, JOB_ROOT),
        )
        .unwrap()
        .job
        .unwrap();

    // 1) Spawn the child worker and wait until its effect has written the canary.
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "kill9_child_role",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(ROLE_ENV, "child")
        .env(ROOT_ENV, &root)
        .env(CANARY_ENV, &canary)
        .env(TOKEN_ENV, &token)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while count_canary(&canary, &token) == 0 {
        assert!(Instant::now() < deadline, "child never reached the effect");
        std::thread::sleep(Duration::from_millis(20));
    }

    // 2) SIGKILL mid-effect (the child is blocked inside the effect).
    child.kill().expect("SIGKILL child");
    let status = child.wait().unwrap();
    assert!(
        !status.success(),
        "child must die by signal, not exit cleanly"
    );

    // 3) Let the lease expire, then run a recovery tick. The daemon owner is
    // the single writer of this namespace (queue-kit invariant), so the
    // restarted worker is the same owner process, not a different owner.
    std::thread::sleep(Duration::from_secs(TTL_SECONDS as u64 + 1));
    let recovery = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut reexecutions = 0u32;
    let tick = recovery
        .tick("daemon-a", 30, &permit(), &mut budget, &mut |_| {
            reexecutions += 1;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&canary)
                .unwrap();
            writeln!(file, "{token}").unwrap();
            EffectResultV1::Succeeded
        })
        .unwrap();

    // The recovery tick must quarantine, not re-run.
    assert_eq!(tick, WorkerTickV1::Idle);
    assert_eq!(reexecutions, 0, "effect re-executed after kill -9");
    assert_eq!(
        count_canary(&canary, &token),
        1,
        "canary count must be exactly 1 after SIGKILL mid-effect"
    );
    let snapshot = recovery.snapshot().unwrap();
    assert_eq!(
        snapshot.job(&job.job_id).unwrap().state,
        JobStateV1::OutcomeUnknown
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn negative_control_canary_absent_when_no_effect_runs() {
    let root = std::env::temp_dir().join(format!("aidens-worker-neg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let canary = root.join("canary.log");
    let token = run_token();
    let ns = namespace(&root);
    let daemon = DaemonControllerV1::open(&root, ns, "daemon-a").unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 1 };
    let tick = daemon
        .tick("daemon-a", 30, &permit(), &mut budget, &mut |_| {
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert_eq!(tick, WorkerTickV1::Idle);
    assert_eq!(count_canary(&canary, &token), 0);
    let _ = std::fs::remove_dir_all(&root);
}
