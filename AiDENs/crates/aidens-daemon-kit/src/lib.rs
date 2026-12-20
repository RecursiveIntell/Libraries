//! Daemon facade for P11 queue, schedule, wake, leases, and safe mode.

use aidens_contracts::{
    ArtifactId, CanonicalToolSideEffectClass, DaemonNamespaceV1, JobStateV1, JobV1,
    QueueHopReportV1, QueueLeaseV1, SafeModeReportV1,
};
use aidens_permit_kit::PermitCheckContextV1;
use aidens_queue_kit::{
    DurableQueueLogV1, EffectOutcomeKindV1, QueueEnqueueOutcomeV1, QueueError, QueueLeaseOutcomeV1,
    QueueSnapshotV1,
};
use aidens_schedule_kit::{due_occurrences, one_shot_occurrence, ScheduleError};
pub use aidens_schedule_kit::{DueOccurrencesV1, RecurrenceRuleV1, RecurringScheduleV1};
use aidens_wake_kit::{wake_signal, WakeError};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Wake(#[from] WakeError),
}

/// What enqueueing a recurring schedule's due window did.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecurringEnqueueReportV1 {
    pub schedule_id: String,
    pub window_start_exclusive: DateTime<Utc>,
    pub window_end_inclusive: DateTime<Utc>,
    pub enqueued: Vec<QueueEnqueueOutcomeV1>,
    pub missed_count: u64,
    pub missed_count_is_lower_bound: bool,
    pub next_due_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct DaemonControllerV1 {
    queue: DurableQueueLogV1,
}

impl DaemonControllerV1 {
    pub fn namespace(
        root_path: impl AsRef<Path>,
        name: impl Into<String>,
        owner: impl Into<String>,
    ) -> DaemonNamespaceV1 {
        let root_path = root_path.as_ref().display().to_string();
        DaemonNamespaceV1::new(name, root_path, owner)
    }

    pub fn open(
        root_path: impl AsRef<Path>,
        namespace: DaemonNamespaceV1,
        owner: impl Into<String>,
    ) -> Result<Self, DaemonError> {
        Ok(Self {
            queue: DurableQueueLogV1::open(root_path, namespace, owner)?,
        })
    }

    pub fn open_read_only(
        root_path: impl AsRef<Path>,
        namespace: DaemonNamespaceV1,
    ) -> Result<Self, DaemonError> {
        Ok(Self {
            queue: DurableQueueLogV1::open_read_only(root_path, namespace)?,
        })
    }

    pub fn queue_root(&self) -> PathBuf {
        self.queue.root_path().to_path_buf()
    }

    pub fn namespace_id(&self) -> ArtifactId {
        self.queue.namespace().namespace_id.clone()
    }

    pub fn enqueue_schedule_occurrence(
        &self,
        schedule_id: impl Into<String>,
        occurrence_key: impl Into<String>,
        due_at: DateTime<Utc>,
        payload: serde_json::Value,
        risk: CanonicalToolSideEffectClass,
    ) -> Result<QueueEnqueueOutcomeV1, DaemonError> {
        let occurrence = one_shot_occurrence(
            self.namespace_id(),
            schedule_id,
            occurrence_key,
            due_at,
            payload,
            risk,
        )?;
        Ok(self.queue.enqueue_from_schedule(occurrence)?)
    }

    /// Enqueue every occurrence of a recurring schedule due in
    /// `(window_start_exclusive, now]`. Safe to call again for an overlapping
    /// window: occurrences share idempotency keys, so the queue drops repeats.
    pub fn enqueue_due_recurring(
        &self,
        schedule: &RecurringScheduleV1,
        window_start_exclusive: DateTime<Utc>,
        now: DateTime<Utc>,
        payload: serde_json::Value,
        risk: CanonicalToolSideEffectClass,
    ) -> Result<RecurringEnqueueReportV1, DaemonError> {
        let due = due_occurrences(
            self.namespace_id(),
            schedule,
            window_start_exclusive,
            now,
            payload,
            risk,
        )?;
        let mut enqueued = Vec::with_capacity(due.occurrences.len());
        for occurrence in due.occurrences {
            enqueued.push(self.queue.enqueue_from_schedule(occurrence)?);
        }
        Ok(RecurringEnqueueReportV1 {
            schedule_id: due.schedule_id,
            window_start_exclusive: due.window_start_exclusive,
            window_end_inclusive: due.window_end_inclusive,
            enqueued,
            missed_count: due.missed_count,
            missed_count_is_lower_bound: due.missed_count_is_lower_bound,
            next_due_at: due.next_due_at,
        })
    }

    pub fn enqueue_wake_signal(
        &self,
        source: impl Into<String>,
        signal_key: impl Into<String>,
        payload: serde_json::Value,
        risk: CanonicalToolSideEffectClass,
    ) -> Result<QueueEnqueueOutcomeV1, DaemonError> {
        let signal = wake_signal(self.namespace_id(), source, signal_key, payload, risk)?;
        Ok(self.queue.enqueue_from_wake(signal)?)
    }

    pub fn enqueue_job(&self, job: JobV1) -> Result<QueueEnqueueOutcomeV1, DaemonError> {
        Ok(self.queue.enqueue_job(job)?)
    }

    pub fn acquire_next(
        &self,
        owner: impl Into<String>,
        ttl_seconds: i64,
    ) -> Result<Option<QueueLeaseOutcomeV1>, DaemonError> {
        Ok(self.queue.acquire_next_lease(owner, ttl_seconds)?)
    }

    pub fn cancel(
        &self,
        job_id: &ArtifactId,
        reason: impl Into<String>,
    ) -> Result<QueueHopReportV1, DaemonError> {
        Ok(self.queue.cancel_job(job_id, reason)?)
    }

    pub fn complete(
        &self,
        job_id: &ArtifactId,
        lease: &QueueLeaseV1,
    ) -> Result<QueueHopReportV1, DaemonError> {
        Ok(self
            .queue
            .complete_job(job_id, Some(lease.lease_id.clone()))?)
    }

    pub fn set_safe_mode(
        &self,
        enabled: bool,
        reason: impl Into<String>,
    ) -> Result<SafeModeReportV1, DaemonError> {
        Ok(self.queue.set_safe_mode(enabled, reason)?)
    }

    pub fn drain(&self, reason: impl Into<String>) -> Result<Vec<QueueHopReportV1>, DaemonError> {
        Ok(self.queue.drain_non_terminal(reason)?)
    }

    pub fn snapshot(&self) -> Result<QueueSnapshotV1, DaemonError> {
        Ok(self.queue.snapshot()?)
    }

    /// Run at most one job through the effect lifecycle. Owns: budget gate,
    /// safe-mode gate, pre-issued permit gate, lease, effect-start record,
    /// effect call, and outcome record. The caller supplies the effect; the
    /// worker does not itself perform physical side effects.
    pub fn tick(
        &self,
        owner: impl Into<String>,
        ttl_seconds: i64,
        permits: &aidens_permit_kit::PermitPolicyV1,
        budget: &mut WorkerBudgetV1,
        effect: &mut dyn FnMut(&JobV1) -> EffectResultV1,
    ) -> Result<WorkerTickV1, DaemonError> {
        if budget.remaining_runs == 0 {
            return Ok(WorkerTickV1::BudgetExhausted);
        }
        let snapshot = self.queue.snapshot()?;
        if snapshot.safe_mode_enabled {
            // Safe mode admits only read-only jobs; a risky lease would be
            // refused by the queue anyway, so report it as blocked.
            let risky_waiting = snapshot.jobs.iter().any(|job| {
                matches!(job.state, JobStateV1::Queued | JobStateV1::Retrying)
                    && job.risk != CanonicalToolSideEffectClass::ReadOnly
            });
            if risky_waiting {
                return Ok(WorkerTickV1::BlockedBySafeMode);
            }
        }
        // One clock for admission and the lease, so a permit cannot be live
        // for the gate and expired for the lease it admits.
        let now = Utc::now();
        let admit = |job: &JobV1| {
            job.risk == CanonicalToolSideEffectClass::ReadOnly
                || permits
                    .grant_for_context(&PermitCheckContextV1::new(
                        job.tool_id.clone(),
                        job.risk.clone(),
                        job.sandbox_root.clone(),
                    ))
                    .is_some_and(|grant| {
                        grant.expires_at.is_some_and(|expires_at| expires_at > now)
                    })
        };
        let outcome = self
            .queue
            .acquire_next_lease_admitted(owner, ttl_seconds, now, &admit)?;
        let Some(leased) = outcome.lease else {
            return Ok(if outcome.refused_job_ids.is_empty() {
                WorkerTickV1::Idle
            } else {
                WorkerTickV1::BlockedByPermit {
                    refused_job_ids: outcome.refused_job_ids,
                }
            });
        };
        budget.remaining_runs = budget.remaining_runs.saturating_sub(1);
        let job_id = leased.job.job_id.clone();
        let lease_id = leased.lease.lease_id.clone();
        self.queue.mark_effect_started(&job_id, &lease_id)?;
        let result = effect(&leased.job);
        let kind = match result {
            EffectResultV1::Succeeded => EffectOutcomeKindV1::Succeeded,
            EffectResultV1::Failed(_) => EffectOutcomeKindV1::Failed,
        };
        let reason = match &result {
            EffectResultV1::Succeeded => "effect-succeeded".to_string(),
            EffectResultV1::Failed(reason) => reason.clone(),
        };
        let outcome_hop = self
            .queue
            .mark_effect_outcome(&job_id, &lease_id, kind, reason)?;
        if result == EffectResultV1::Succeeded {
            let hop = self.queue.complete_job(&job_id, Some(lease_id.clone()))?;
            return Ok(WorkerTickV1::Ran {
                job_id,
                completion: hop,
            });
        }
        Ok(WorkerTickV1::Ran {
            job_id,
            completion: outcome_hop,
        })
    }
}

/// Bounds one worker invocation. `remaining_runs` is decremented per effect.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorkerBudgetV1 {
    pub remaining_runs: u32,
}

/// Result of a single effect invocation as reported by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectResultV1 {
    Succeeded,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerTickV1 {
    Idle,
    BudgetExhausted,
    BlockedBySafeMode,
    BlockedByPermit {
        refused_job_ids: Vec<ArtifactId>,
    },
    Ran {
        job_id: ArtifactId,
        completion: QueueHopReportV1,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidens_contracts::JobStateV1;

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("aidens-daemon-p11-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn daemon_restart_preserves_jobs_and_cancelled_state() {
        let root = temp_root("restart");
        let ns = DaemonControllerV1::namespace(&root, "daemon-restart", "daemon-a");
        let daemon = DaemonControllerV1::open(&root, ns.clone(), "daemon-a").unwrap();
        let outcome = daemon
            .enqueue_schedule_occurrence(
                "once",
                "occurrence-1",
                Utc::now(),
                serde_json::json!({"task":"work"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        let job = outcome.job.unwrap();
        daemon.cancel(&job.job_id, "operator-cancelled").unwrap();

        let restarted = DaemonControllerV1::open(&root, ns, "daemon-a").unwrap();
        let snapshot = restarted.snapshot().unwrap();
        assert_eq!(snapshot.jobs.len(), 1);
        assert_eq!(snapshot.jobs[0].state, JobStateV1::Cancelled);
        assert!(restarted.acquire_next("daemon-a", 30).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recurring_schedule_enqueues_due_runs_once_across_overlapping_windows() {
        let root = temp_root("recurring");
        let ns = DaemonControllerV1::namespace(&root, "daemon-recurring", "daemon-a");
        let daemon = DaemonControllerV1::open(&root, ns, "daemon-a").unwrap();
        let anchor = DateTime::parse_from_rfc3339("2026-12-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let schedule = RecurringScheduleV1 {
            schedule_id: "hourly".into(),
            rule: RecurrenceRuleV1::Interval {
                anchor,
                every_seconds: 3600,
            },
            max_catch_up: 3,
        };
        let now = anchor + chrono::Duration::minutes(150);
        let first = daemon
            .enqueue_due_recurring(
                &schedule,
                anchor - chrono::Duration::seconds(1),
                now,
                serde_json::json!({"task":"refresh"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        assert_eq!(first.enqueued.len(), 3);
        assert!(first.enqueued.iter().all(|outcome| outcome.enqueued));
        assert_eq!(first.missed_count, 0);

        let again = daemon
            .enqueue_due_recurring(
                &schedule,
                anchor - chrono::Duration::seconds(1),
                now,
                serde_json::json!({"task":"refresh"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        assert!(again.enqueued.iter().all(|outcome| !outcome.enqueued));
        assert_eq!(daemon.snapshot().unwrap().jobs.len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn repeated_schedule_occurrence_suppresses_duplicate_job() {
        let root = temp_root("duplicate");
        let ns = DaemonControllerV1::namespace(&root, "daemon-duplicate", "daemon-a");
        let daemon = DaemonControllerV1::open(&root, ns, "daemon-a").unwrap();
        let first = daemon
            .enqueue_schedule_occurrence(
                "once",
                "same-logical-occurrence",
                Utc::now(),
                serde_json::json!({"task":"work"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        let second = daemon
            .enqueue_schedule_occurrence(
                "once",
                "same-logical-occurrence",
                Utc::now(),
                serde_json::json!({"task":"work"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        assert!(first.enqueued);
        assert!(!second.enqueued);
        assert!(second.duplicate_suppression_receipt.is_some());
        assert_eq!(daemon.snapshot().unwrap().jobs.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_mode_blocks_risky_wake_and_allows_drain() {
        let root = temp_root("safe");
        let ns = DaemonControllerV1::namespace(&root, "daemon-safe", "daemon-a");
        let daemon = DaemonControllerV1::open(&root, ns, "daemon-a").unwrap();
        daemon.set_safe_mode(true, "operator-safe-mode").unwrap();
        let blocked = daemon
            .enqueue_wake_signal(
                "filesystem",
                "dangerous-change",
                serde_json::json!({"cmd":"cargo test"}),
                CanonicalToolSideEffectClass::Admin,
            )
            .unwrap();
        assert!(!blocked.enqueued);
        assert!(blocked.safe_mode_receipt.is_some());

        daemon
            .enqueue_wake_signal(
                "filesystem",
                "inspect-change",
                serde_json::json!({"path":"README.md"}),
                CanonicalToolSideEffectClass::ReadOnly,
            )
            .unwrap();
        assert_eq!(daemon.snapshot().unwrap().jobs.len(), 1);
        assert_eq!(daemon.drain("safe-mode-drain").unwrap().len(), 1);
        assert_eq!(
            daemon.snapshot().unwrap().jobs[0].state,
            JobStateV1::Cancelled
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
