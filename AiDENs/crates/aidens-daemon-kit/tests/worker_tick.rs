//! worker-tick witnesses, exercised through the public daemon-kit API.

use aidens_contracts::PermitGrantV1;
use aidens_contracts::{CanonicalToolSideEffectClass, DaemonNamespaceV1, JobStateV1, JobV1};
use aidens_daemon_kit::{DaemonControllerV1, EffectResultV1, WorkerBudgetV1, WorkerTickV1};
use aidens_permit_kit::PermitPolicyV1;
use std::path::PathBuf;

fn temp_root(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("aidens-worker-tick-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn ns(root: &std::path::Path) -> DaemonNamespaceV1 {
    DaemonControllerV1::namespace(root, "g6", "daemon-a")
}

const JOB_TOOL: &str = "aidens:worker-test:1";
const JOB_ROOT: &str = "/tmp/aidens-worker-test";

fn job_with_scope(
    ns: &DaemonNamespaceV1,
    key: &str,
    risk: CanonicalToolSideEffectClass,
    tool_id: &str,
    sandbox_root: &str,
) -> JobV1 {
    JobV1::new(
        ns.namespace_id.clone(),
        key,
        "manual",
        serde_json::json!({"work": true}),
        risk,
        None,
        None,
    )
    .with_effect_scope(tool_id, sandbox_root)
}

fn job(ns: &DaemonNamespaceV1, key: &str, risk: CanonicalToolSideEffectClass) -> JobV1 {
    job_with_scope(ns, key, risk, JOB_TOOL, JOB_ROOT)
}

fn scoped_write_permit(tool_id: &str, sandbox_root: &str) -> PermitPolicyV1 {
    let mut grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Write,
        tool_id,
        sandbox_root,
        "operator-test",
    );
    grant.expires_at = Some(chrono::Utc::now() + chrono::Duration::minutes(15));
    PermitPolicyV1::default().with_grant(grant)
}

fn write_permit() -> PermitPolicyV1 {
    scoped_write_permit(JOB_TOOL, JOB_ROOT)
}

#[test]
fn tick_runs_one_read_only_job_to_completion() {
    let root = temp_root("happy");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:happy",
            CanonicalToolSideEffectClass::ReadOnly,
        ))
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick(
            "daemon-a",
            60,
            &PermitPolicyV1::default(),
            &mut budget,
            &mut |_| {
                calls += 1;
                EffectResultV1::Succeeded
            },
        )
        .unwrap();
    assert!(matches!(tick, WorkerTickV1::Ran { .. }));
    assert_eq!(calls, 1);
    assert_eq!(budget.remaining_runs, 4);
    assert_eq!(
        daemon.snapshot().unwrap().jobs[0].state,
        JobStateV1::Completed
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tick_failed_effect_is_retrying_not_completed() {
    let root = temp_root("failed");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:failed",
            CanonicalToolSideEffectClass::ReadOnly,
        ))
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let tick = daemon
        .tick(
            "daemon-a",
            60,
            &PermitPolicyV1::default(),
            &mut budget,
            &mut |_| EffectResultV1::Failed("tool-error".into()),
        )
        .unwrap();
    assert!(matches!(tick, WorkerTickV1::Ran { .. }));
    assert_eq!(
        daemon.snapshot().unwrap().jobs[0].state,
        JobStateV1::Retrying
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tick_budget_zero_runs_nothing() {
    let root = temp_root("budget");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:budget",
            CanonicalToolSideEffectClass::ReadOnly,
        ))
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 0 };
    let mut calls = 0u32;
    let tick = daemon
        .tick(
            "daemon-a",
            60,
            &PermitPolicyV1::default(),
            &mut budget,
            &mut |_| {
                calls += 1;
                EffectResultV1::Succeeded
            },
        )
        .unwrap();
    assert_eq!(tick, WorkerTickV1::BudgetExhausted);
    assert_eq!(calls, 0);
    assert_eq!(daemon.snapshot().unwrap().jobs[0].state, JobStateV1::Queued);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tick_risky_job_without_preissued_permit_is_refused_and_never_runs() {
    let root = temp_root("no-permit");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    let risky = daemon
        .enqueue_job(job(
            &ns,
            "job:write-no-permit",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap()
        .job
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick(
            "daemon-a",
            60,
            &PermitPolicyV1::default(),
            &mut budget,
            &mut |_| {
                calls += 1;
                EffectResultV1::Succeeded
            },
        )
        .unwrap();
    assert_eq!(
        tick,
        WorkerTickV1::BlockedByPermit {
            refused_job_ids: vec![risky.job_id.clone()]
        }
    );
    assert_eq!(calls, 0);
    assert_eq!(budget.remaining_runs, 5, "a refused job consumes no budget");
    let snapshot = daemon.snapshot().unwrap();
    assert_eq!(
        snapshot.job(&risky.job_id).unwrap().state,
        JobStateV1::Queued
    );
    assert_eq!(snapshot.job(&risky.job_id).unwrap().attempt_count, 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tick_risky_job_with_preissued_permit_runs() {
    let root = temp_root("with-permit");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:write-permit",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let tick = daemon
        .tick("daemon-a", 60, &write_permit(), &mut budget, &mut |_| {
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert!(matches!(tick, WorkerTickV1::Ran { .. }));
    assert_eq!(
        daemon.snapshot().unwrap().jobs[0].state,
        JobStateV1::Completed
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tick_live_permit_for_another_tool_or_root_does_not_admit_job() {
    for (case, job_tool, job_root, grant_tool, grant_root) in [
        ("wrong-tool", "tool-a", "/scope/a", "tool-b", "/scope/a"),
        ("wrong-root", "tool-a", "/scope/a", "tool-a", "/scope/b"),
    ] {
        let root = temp_root(case);
        let namespace = ns(&root);
        let daemon = DaemonControllerV1::open(&root, namespace.clone(), "daemon-a").unwrap();
        let risky = daemon
            .enqueue_job(job_with_scope(
                &namespace,
                &format!("job:{case}"),
                CanonicalToolSideEffectClass::Write,
                job_tool,
                job_root,
            ))
            .unwrap()
            .job
            .unwrap();
        let permits = scoped_write_permit(grant_tool, grant_root);
        let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
        let mut calls = 0u32;
        let tick = daemon
            .tick("daemon-a", 60, &permits, &mut budget, &mut |_| {
                calls += 1;
                EffectResultV1::Succeeded
            })
            .unwrap();
        assert_eq!(
            tick,
            WorkerTickV1::BlockedByPermit {
                refused_job_ids: vec![risky.job_id.clone()],
            },
            "a live grant with a mismatched {case} must be refused"
        );
        assert_eq!(calls, 0, "effect must not run for mismatched {case}");
        assert_eq!(budget.remaining_runs, 5);
        assert_eq!(
            daemon.snapshot().unwrap().job(&risky.job_id).unwrap().state,
            JobStateV1::Queued
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Entering safe mode quarantines existing risky jobs (queue-kit owner
/// semantics). The worker then has nothing to run and must not run anything.
#[test]
fn tick_safe_mode_quarantines_risky_work_and_runs_nothing() {
    let root = temp_root("safe-mode");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    let risky = daemon
        .enqueue_job(job(
            &ns,
            "job:safe-risky",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap()
        .job
        .unwrap();
    daemon.set_safe_mode(true, "operator-safe-mode").unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick("daemon-a", 60, &write_permit(), &mut budget, &mut |_| {
            calls += 1;
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert_eq!(tick, WorkerTickV1::Idle);
    assert_eq!(calls, 0);
    assert_eq!(
        daemon.snapshot().unwrap().job(&risky.job_id).unwrap().state,
        JobStateV1::Cancelled
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Safe mode flag set while a risky job is still waiting (the durable flag
/// is read by the worker before any lease) must be reported as blocked.
#[test]
fn tick_safe_mode_reports_blocked_when_risky_work_still_waiting() {
    let root = temp_root("safe-blocked");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:safe-waiting",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap();
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    // A namespace opened with safe_mode_enabled=true makes the worker's
    // safe-mode branch the live gate for a risky job still in the queue.
    let safe_daemon =
        DaemonControllerV1::open(&root, ns.clone().with_safe_mode(true), "daemon-a").unwrap();
    let tick = safe_daemon
        .tick("daemon-a", 60, &write_permit(), &mut budget, &mut |_| {
            calls += 1;
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert_eq!(tick, WorkerTickV1::BlockedBySafeMode);
    assert_eq!(calls, 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// A write job waiting for an unattended worker must NOT run on a permit that
/// has expired. The worker gate has to honour the same lifecycle as the tool
/// dispatcher's gate (expiry), not just the risk class.
#[test]
fn tick_expired_permit_does_not_admit_risky_job() {
    let root = temp_root("expired-permit");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:write-expired",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap();
    let mut grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Write,
        JOB_TOOL,
        JOB_ROOT,
        "operator-test",
    );
    grant.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(60));
    let permits = PermitPolicyV1::default().with_grant(grant);
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick("daemon-a", 60, &permits, &mut budget, &mut |_| {
            calls += 1;
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert!(
        matches!(tick, WorkerTickV1::BlockedByPermit { .. }),
        "expired permit must not admit a write job, got {tick:?}"
    );
    assert_eq!(calls, 0, "effect must not run on an expired permit");
    assert_eq!(budget.remaining_runs, 5);
    let _ = std::fs::remove_dir_all(&root);
}

/// Same for a revoked permit: the append-only revocation record wins.
#[test]
fn tick_revoked_permit_does_not_admit_risky_job() {
    let root = temp_root("revoked-permit");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:write-revoked",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap();
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Write,
        JOB_TOOL,
        JOB_ROOT,
        "operator-test",
    );
    let revocation = aidens_permit_kit::PermitRevocationV1::for_grant(
        &grant,
        "operator-test",
        "operator-revoked",
        chrono::Utc::now(),
    );
    let permits = PermitPolicyV1::default()
        .with_grant(grant)
        .with_revocation(revocation);
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick("daemon-a", 60, &permits, &mut budget, &mut |_| {
            calls += 1;
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert!(
        matches!(tick, WorkerTickV1::BlockedByPermit { .. }),
        "revoked permit must not admit a write job, got {tick:?}"
    );
    assert_eq!(calls, 0, "effect must not run on a revoked permit");
    let _ = std::fs::remove_dir_all(&root);
}

/// Unattended work needs a bounded permit. A grant with no expiry would admit
/// writes for as long as the worker runs, so the worker refuses it.
#[test]
fn tick_permit_without_expiry_does_not_admit_unattended_risky_job() {
    let root = temp_root("unbounded-permit");
    let ns = ns(&root);
    let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
    daemon
        .enqueue_job(job(
            &ns,
            "job:write-unbounded",
            CanonicalToolSideEffectClass::Write,
        ))
        .unwrap();
    let permits = PermitPolicyV1::default().with_grant(PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Write,
        JOB_TOOL,
        JOB_ROOT,
        "operator-test",
    ));
    let mut budget = WorkerBudgetV1 { remaining_runs: 5 };
    let mut calls = 0u32;
    let tick = daemon
        .tick("daemon-a", 60, &permits, &mut budget, &mut |_| {
            calls += 1;
            EffectResultV1::Succeeded
        })
        .unwrap();
    assert!(
        matches!(tick, WorkerTickV1::BlockedByPermit { .. }),
        "a permit with no expiry must not admit unattended writes, got {tick:?}"
    );
    assert_eq!(calls, 0);
    let _ = std::fs::remove_dir_all(&root);
}
