//! View models: plain data built from AiDENs records, with no rendering.
//!
//! Every screen is built here first so its content can be tested headless.
//! The HTML layer only formats these structs.

use crate::approvals::{status_for, ApprovalStatusV1};
use crate::workspace::{AgentEntryV1, LoadedRunV1, QueueReadV1, ScheduleFileV1};
use aidens_app_kit::AiDENsProfile;
use aidens_contracts::canonical_stack::ForgeDispatchOutcomeV1;
use aidens_contracts::{
    ApprovalDecisionV1, ApprovalRequestV1, JobStateV1, PermitUseReportV1, ToolInvocationOutcomeV1,
};
use aidens_schedule_kit::RecurrenceRuleV1;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

/// One line of the runs list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRowV1 {
    pub dir_name: String,
    pub run_id: String,
    pub profile: String,
    pub outcome: String,
    pub failure_class: String,
    pub started_at: Option<DateTime<Utc>>,
    pub pending_approvals: usize,
    pub approval_requests: usize,
    /// `None` when the run has no receipt log or it could not be read.
    pub receipt_chain_verified: Option<bool>,
    /// `None` when the run has no run bundle store record.
    pub bundle_digest_verified: Option<bool>,
    pub read_errors: Vec<String>,
}

/// One approval request with where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRowV1 {
    pub run_dir_name: String,
    pub request: ApprovalRequestV1,
    pub status: ApprovalStatusV1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRowV1 {
    pub receipt_id: String,
    pub tool_id: String,
    pub outcome: String,
    pub succeeded: bool,
    pub permit_grant_id: Option<String>,
    pub approval_request_id: Option<String>,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermitUseRowV1 {
    pub receipt_id: String,
    pub permit_id: String,
    pub tool_id: String,
    pub allowed: bool,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptRowV1 {
    pub sequence_number: u64,
    pub receipt_id: String,
    pub owner_crate: String,
    pub schema_name: String,
    pub content_digest: String,
    pub digest_verified: bool,
    pub recorded_at: String,
}

/// Everything the run detail screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDetailV1 {
    pub row: RunRowV1,
    pub task_text: Option<String>,
    pub final_text: Option<String>,
    pub failure_reason_codes: Vec<String>,
    pub support_tier: Option<String>,
    pub replay_link: Option<String>,
    pub bundle_content_digest: Option<String>,
    pub approvals: Vec<ApprovalRowV1>,
    pub tools: Vec<ToolRowV1>,
    pub permit_uses: Vec<PermitUseRowV1>,
    /// Memory grounding receipts for this run (D-G3): the durable-root
    /// injected/refused outcome, as recorded by the runner. Empty when the
    /// run report is unreadable.
    pub memory_grounding: Vec<String>,
    pub receipts: Vec<ReceiptRowV1>,
    pub warnings: Vec<String>,
}

fn dispatch_label(outcome: &ForgeDispatchOutcomeV1) -> &'static str {
    match outcome {
        ForgeDispatchOutcomeV1::Succeeded => "succeeded",
        ForgeDispatchOutcomeV1::Failed => "failed",
        ForgeDispatchOutcomeV1::Degraded => "degraded",
        ForgeDispatchOutcomeV1::Cancelled => "cancelled",
        ForgeDispatchOutcomeV1::Exhausted => "exhausted",
    }
}

/// Every decision known for a run: its own report's plus the workspace log.
fn decisions_for(run: &LoadedRunV1, logged: &[ApprovalDecisionV1]) -> Vec<ApprovalDecisionV1> {
    let mut all = match &run.report {
        Ok(report) => report.approval_decisions.clone(),
        Err(_) => Vec::new(),
    };
    all.extend(logged.iter().cloned());
    all
}

pub fn approval_rows(run: &LoadedRunV1, logged: &[ApprovalDecisionV1]) -> Vec<ApprovalRowV1> {
    let Ok(report) = &run.report else {
        return Vec::new();
    };
    let decisions = decisions_for(run, logged);
    report
        .approval_requests
        .iter()
        .map(|request| ApprovalRowV1 {
            run_dir_name: run.dir_name.clone(),
            status: status_for(request, &decisions),
            request: request.clone(),
        })
        .collect()
}

pub fn run_row(run: &LoadedRunV1, logged: &[ApprovalDecisionV1]) -> RunRowV1 {
    let mut read_errors = Vec::new();
    let approvals = approval_rows(run, logged);
    let (run_id, started_at) = match &run.report {
        Ok(report) => (
            report.context.run_id.as_str().to_string(),
            Some(report.context.started_at),
        ),
        Err(error) => {
            read_errors.push(error.clone());
            (String::new(), None)
        }
    };
    let (profile, outcome, failure_class) = match &run.bundle {
        Some(Ok(bundle)) => (
            bundle.profile.clone(),
            dispatch_label(&bundle.canonical_execution_context.dispatch_outcome).to_string(),
            match format!("{:?}", bundle.failure.class).as_str() {
                "None" => String::new(),
                class => class.to_string(),
            },
        ),
        Some(Err(error)) => {
            read_errors.push(error.clone());
            ("?".into(), "unreadable".into(), "?".into())
        }
        None => ("?".into(), "no run bundle".into(), "?".into()),
    };
    let receipt_chain_verified = match &run.receipts {
        Ok(check) => Some(check.chain_verified),
        Err(error) => {
            read_errors.push(error.clone());
            None
        }
    };
    let bundle_digest_verified = match &run.bundle_store {
        Some(Ok(check)) => Some(check.digest_verified),
        Some(Err(error)) => {
            read_errors.push(error.clone());
            Some(false)
        }
        None => None,
    };
    RunRowV1 {
        dir_name: run.dir_name.clone(),
        run_id,
        profile,
        outcome,
        failure_class,
        started_at,
        pending_approvals: approvals
            .iter()
            .filter(|row| row.status == ApprovalStatusV1::Pending)
            .count(),
        approval_requests: approvals.len(),
        receipt_chain_verified,
        bundle_digest_verified,
        read_errors,
    }
}

fn permit_use_row(report: &PermitUseReportV1) -> PermitUseRowV1 {
    PermitUseRowV1 {
        receipt_id: report.receipt_id.as_str().to_string(),
        permit_id: report.permit_id.as_str().to_string(),
        tool_id: report.tool_id.clone(),
        allowed: report.allowed,
        reason_codes: report.reason_codes.clone(),
    }
}

pub fn run_detail(run: &LoadedRunV1, logged: &[ApprovalDecisionV1]) -> RunDetailV1 {
    let row = run_row(run, logged);
    let approvals = approval_rows(run, logged);
    // Memory outcome is recorded in the run bundle (typed receipt strings from
    // the runner: durable-root / injected hit ids / refused reason).
    let memory_grounding = match &run.bundle {
        Some(Ok(bundle)) => bundle.memory_grounding_receipts.clone(),
        _ => Vec::new(),
    };
    let (tools, permit_uses, warnings) = match &run.report {
        Ok(report) => (
            report
                .tool_invocation_receipts
                .iter()
                .map(|receipt| ToolRowV1 {
                    receipt_id: receipt.receipt_id.as_str().to_string(),
                    tool_id: receipt.tool_id.clone(),
                    outcome: match receipt.outcome {
                        ToolInvocationOutcomeV1::Started => "started",
                        ToolInvocationOutcomeV1::Succeeded => "succeeded",
                        ToolInvocationOutcomeV1::Failed => "failed",
                    }
                    .to_string(),
                    succeeded: receipt.succeeded,
                    permit_grant_id: receipt
                        .permit_grant_id
                        .as_ref()
                        .map(|id| id.as_str().to_string()),
                    approval_request_id: receipt
                        .approval_request_id
                        .as_ref()
                        .map(|id| id.as_str().to_string()),
                    reason_codes: receipt.reason_codes.clone(),
                })
                .collect(),
            report
                .permit_use_receipts
                .iter()
                .map(permit_use_row)
                .collect(),
            report.warnings.clone(),
        ),
        Err(_) => (Vec::new(), Vec::new(), Vec::new()),
    };
    let receipts = match &run.receipts {
        Ok(check) => check
            .entries
            .iter()
            .map(|entry| ReceiptRowV1 {
                sequence_number: entry.sequence_number,
                receipt_id: entry.receipt_id.clone(),
                owner_crate: entry.owner_crate.clone(),
                schema_name: entry.schema_name.clone(),
                content_digest: entry.content_digest.hex().to_string(),
                digest_verified: entry.verify_digest(),
                recorded_at: entry.recorded_at.clone(),
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    let (failure_reason_codes, support_tier, replay_link) = match &run.bundle {
        Some(Ok(bundle)) => (
            bundle.failure.reason_codes.clone(),
            Some(bundle.support.support_tier.clone()),
            bundle.canonical_execution_context.replay_link.clone(),
        ),
        _ => (Vec::new(), None, None),
    };
    let bundle_content_digest = match &run.bundle_store {
        Some(Ok(check)) => Some(check.content_digest.clone()),
        _ => None,
    };
    RunDetailV1 {
        row,
        task_text: run.task_text.clone(),
        final_text: run.final_text.clone(),
        failure_reason_codes,
        support_tier,
        replay_link,
        bundle_content_digest,
        approvals,
        tools,
        permit_uses,
        memory_grounding,
        receipts,
        warnings,
    }
}

/// Pending requests across runs, oldest request first so nothing waits
/// behind newer asks.
pub fn pending_approvals(
    runs: &[LoadedRunV1],
    logged: &[ApprovalDecisionV1],
) -> Vec<ApprovalRowV1> {
    let mut rows = runs
        .iter()
        .flat_map(|run| approval_rows(run, logged))
        .filter(|row| row.status == ApprovalStatusV1::Pending)
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.request.requested_at);
    // Request IDs are content-derived, so the same ask from two runs is one
    // request and one decision answers both; list it once.
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|row| seen.insert(row.request.request_id.clone()));
    rows
}

/// One line of the queue table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRowV1 {
    pub job_id: String,
    pub state: String,
    pub source_kind: String,
    pub risk: String,
    pub idempotency_key: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub lease_id: Option<String>,
    pub reason_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRowV1 {
    pub file_name: String,
    pub schedule_id: String,
    pub rule: String,
    pub max_catch_up: u32,
    /// Next due time strictly after now, or why it cannot be computed.
    pub next_due: Result<DateTime<Utc>, String>,
    /// Jobs in the queue that came from this schedule.
    pub queued_jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueStateViewV1 {
    Ready {
        namespace_id: String,
        safe_mode_enabled: bool,
        state_counts: BTreeMap<String, usize>,
        jobs: Vec<JobRowV1>,
        active_leases: usize,
        records_seen: usize,
    },
    NotCreated {
        log_path: String,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueViewV1 {
    pub queue_root: String,
    pub queue_name: String,
    pub state: QueueStateViewV1,
    pub schedules: Vec<ScheduleRowV1>,
}

pub fn job_state_label(state: &JobStateV1) -> &'static str {
    match state {
        JobStateV1::Queued => "queued",
        JobStateV1::Leased => "leased",
        JobStateV1::Running => "running",
        JobStateV1::Completed => "completed",
        JobStateV1::Retrying => "retrying",
        JobStateV1::Cancelled => "cancelled",
        JobStateV1::Poisoned => "poisoned",
        JobStateV1::OutcomeUnknown => "outcome-unknown",
    }
}

pub fn rule_summary(rule: &RecurrenceRuleV1) -> String {
    match rule {
        RecurrenceRuleV1::Interval {
            anchor,
            every_seconds,
        } => format!("every {every_seconds}s from {}", anchor.to_rfc3339()),
        RecurrenceRuleV1::Daily {
            hour,
            minute,
            utc_offset_minutes,
            time_zone,
        } => format!(
            "daily at {hour:02}:{minute:02} ({})",
            zone_label(*utc_offset_minutes, time_zone.as_deref())
        ),
        RecurrenceRuleV1::Weekly {
            weekdays,
            hour,
            minute,
            utc_offset_minutes,
            time_zone,
        } => format!(
            "weekly on {} at {hour:02}:{minute:02} ({})",
            weekdays.join(","),
            zone_label(*utc_offset_minutes, time_zone.as_deref())
        ),
    }
}

fn zone_label(utc_offset_minutes: i32, time_zone: Option<&str>) -> String {
    match time_zone {
        Some(zone) => format!("{zone}, follows daylight saving"),
        None => format!("UTC offset {utc_offset_minutes} min"),
    }
}

pub fn queue_view(
    queue_root: &str,
    queue_name: &str,
    queue: &QueueReadV1,
    schedules: &[ScheduleFileV1],
    now: DateTime<Utc>,
) -> QueueViewV1 {
    let (state, schedule_prefix, jobs_for_count) = match queue {
        QueueReadV1::Snapshot(snapshot) => {
            let mut state_counts = BTreeMap::new();
            let mut jobs = snapshot
                .jobs
                .iter()
                .map(|job| {
                    *state_counts
                        .entry(job_state_label(&job.state).to_string())
                        .or_insert(0) += 1;
                    JobRowV1 {
                        job_id: job.job_id.as_str().to_string(),
                        state: job_state_label(&job.state).to_string(),
                        source_kind: job.source_kind.clone(),
                        risk: job.risk.to_string(),
                        idempotency_key: job.idempotency_key.clone(),
                        created_at: job.created_at,
                        updated_at: job.updated_at,
                        lease_id: job.lease_id.as_ref().map(|id| id.as_str().to_string()),
                        reason_codes: job.reason_codes.clone(),
                    }
                })
                .collect::<Vec<_>>();
            jobs.sort_by_key(|job| std::cmp::Reverse(job.updated_at));
            let keys = jobs
                .iter()
                .map(|job| job.idempotency_key.clone())
                .collect::<Vec<_>>();
            (
                QueueStateViewV1::Ready {
                    namespace_id: snapshot.namespace.namespace_id.as_str().to_string(),
                    safe_mode_enabled: snapshot.safe_mode_enabled,
                    state_counts,
                    jobs,
                    active_leases: snapshot.leases.iter().filter(|lease| lease.active).count(),
                    records_seen: snapshot.records_seen,
                },
                Some(format!(
                    "schedule:{}:",
                    snapshot.namespace.namespace_id.as_str()
                )),
                keys,
            )
        }
        QueueReadV1::NotCreated { log_path } => (
            QueueStateViewV1::NotCreated {
                log_path: log_path.clone(),
            },
            None,
            Vec::new(),
        ),
        QueueReadV1::Failed(error) => (QueueStateViewV1::Failed(error.clone()), None, Vec::new()),
    };
    let schedules = schedules
        .iter()
        .map(|file| match &file.schedule {
            Ok(schedule) => ScheduleRowV1 {
                file_name: file.file_name.clone(),
                schedule_id: schedule.schedule_id.clone(),
                rule: rule_summary(&schedule.rule),
                max_catch_up: schedule.max_catch_up,
                next_due: schedule
                    .rule
                    .next_after(now)
                    .map_err(|error| error.to_string()),
                queued_jobs: schedule_prefix.as_ref().map_or(0, |prefix| {
                    let prefix = format!("{prefix}{}:", schedule.schedule_id);
                    jobs_for_count
                        .iter()
                        .filter(|key| key.starts_with(&prefix))
                        .count()
                }),
            },
            Err(error) => ScheduleRowV1 {
                file_name: file.file_name.clone(),
                schedule_id: String::new(),
                rule: String::new(),
                max_catch_up: 0,
                next_due: Err(error.clone()),
                queued_jobs: 0,
            },
        })
        .collect();
    QueueViewV1 {
        queue_root: queue_root.to_string(),
        queue_name: queue_name.to_string(),
        state,
        schedules,
    }
}

/// One profile with its expanded plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRowV1 {
    pub id: String,
    pub support_tier: String,
    pub note: String,
    pub enabled_tool_bundles: Vec<String>,
    pub disabled_tool_bundles: Vec<String>,
    pub risks: Vec<String>,
    /// The `AgentSpecV1.profile` value agents run under for this profile,
    /// when the agent runner accepts one.
    pub agent_spec_profile: Option<&'static str>,
    pub selected: bool,
    pub plan_error: Option<String>,
}

/// Which `AgentSpecV1.profile` value belongs to a framework profile. The agent
/// runner accepts `coding`, `memory`, `research` and `custom-local` only.
pub fn agent_spec_profile_for(profile: AiDENsProfile) -> Option<&'static str> {
    match profile {
        AiDENsProfile::CodingAgent => Some("coding"),
        AiDENsProfile::MemoryAgent => Some("memory"),
        AiDENsProfile::ResearchWorkbench => Some("research"),
        AiDENsProfile::ChatOnly
        | AiDENsProfile::AutonomousDaemon
        | AiDENsProfile::DesktopAssistant => None,
    }
}

pub fn profile_rows(selected: AiDENsProfile) -> Vec<ProfileRowV1> {
    AiDENsProfile::all()
        .into_iter()
        .map(|profile| {
            let base = ProfileRowV1 {
                id: profile.id().to_string(),
                support_tier: profile.product_surface_status().to_string(),
                note: profile.product_surface_note().to_string(),
                enabled_tool_bundles: Vec::new(),
                disabled_tool_bundles: Vec::new(),
                risks: Vec::new(),
                agent_spec_profile: agent_spec_profile_for(profile),
                selected: profile == selected,
                plan_error: None,
            };
            match profile.expand("aidens-desktop") {
                Ok(plan) => ProfileRowV1 {
                    enabled_tool_bundles: plan.enabled_tool_bundles,
                    disabled_tool_bundles: plan.disabled_tool_bundles,
                    risks: plan
                        .risk_disclosures
                        .iter()
                        .map(|risk| {
                            format!(
                                "{}: {}{}",
                                risk.risk_class,
                                risk.reason,
                                if risk.granted_by_default {
                                    " (granted by default)"
                                } else {
                                    ""
                                }
                            )
                        })
                        .collect(),
                    ..base
                },
                Err(error) => ProfileRowV1 {
                    plan_error: Some(error.to_string()),
                    ..base
                },
            }
        })
        .collect()
}

/// An agent the start form can offer, filtered by the selected profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOptionV1 {
    pub dir_name: String,
    pub display_name: String,
    pub spec_profile: String,
    pub default_task: Option<String>,
    pub matches_selected_profile: bool,
    pub error: Option<String>,
}

pub fn agent_options(agents: &[AgentEntryV1], selected: AiDENsProfile) -> Vec<AgentOptionV1> {
    let wanted = agent_spec_profile_for(selected);
    agents
        .iter()
        .map(|agent| match &agent.spec {
            Ok(spec) => AgentOptionV1 {
                dir_name: agent.dir_name.clone(),
                display_name: spec.display_name.clone(),
                spec_profile: spec.profile.clone(),
                default_task: agent.default_task.clone(),
                matches_selected_profile: wanted
                    .is_some_and(|wanted| spec.profile.eq_ignore_ascii_case(wanted)),
                error: None,
            },
            Err(error) => AgentOptionV1 {
                dir_name: agent.dir_name.clone(),
                display_name: agent.dir_name.clone(),
                spec_profile: String::new(),
                default_task: agent.default_task.clone(),
                matches_selected_profile: false,
                error: Some(error.clone()),
            },
        })
        .collect()
}

/// Approved, still-standing decisions the start form can attach as permits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermitOptionV1 {
    pub decision_id: String,
    pub tool_id: String,
    pub risk: String,
    pub sandbox_root: String,
    pub decided_by: String,
}

pub fn permit_options(decisions: &[ApprovalDecisionV1]) -> Vec<PermitOptionV1> {
    decisions
        .iter()
        .filter(|decision| decision.approved)
        .filter(|decision| {
            !decisions.iter().any(|other| {
                other.request_id == decision.request_id
                    && other.decided_at > decision.decided_at
                    && !other.approved
            })
        })
        .filter_map(|decision| {
            decision.permit_grant.as_ref().map(|grant| PermitOptionV1 {
                decision_id: decision.decision_id.as_str().to_string(),
                tool_id: grant.tool_id.clone(),
                risk: grant.risk_class.to_string(),
                sandbox_root: grant.sandbox_root.clone(),
                decided_by: decision.decided_by.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::{build_decision, OperatorChoiceV1};
    use aidens_contracts::CanonicalToolSideEffectClass;

    #[test]
    fn every_profile_expands_and_only_runner_profiles_map_to_agent_specs() {
        let rows = profile_rows(AiDENsProfile::DesktopAssistant);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows.iter().filter(|row| row.selected).count(), 1);
        for row in &rows {
            assert!(row.plan_error.is_none(), "{}: {:?}", row.id, row.plan_error);
            assert!(
                !row.risks
                    .iter()
                    .any(|risk| risk.contains("granted by default")),
                "{} grants a risk by default",
                row.id
            );
        }
        let desktop = rows
            .iter()
            .find(|row| row.id == aidens_profile_desktop::PROFILE_ID);
        assert!(desktop.is_some_and(|row| row.selected && row.agent_spec_profile.is_none()));
        assert_eq!(
            agent_spec_profile_for(AiDENsProfile::CodingAgent),
            Some("coding")
        );
    }

    #[test]
    fn permit_options_drop_denials_and_superseded_approvals() -> anyhow::Result<()> {
        let request = ApprovalRequestV1::scoped(
            "aidens:patch-apply:1",
            CanonicalToolSideEffectClass::Write,
            "/ws/sandbox",
            "side-effect tool requires explicit scoped permit",
        );
        let approval = build_decision(&request, OperatorChoiceV1::Approve, "josh", 900)?;
        assert_eq!(permit_options(std::slice::from_ref(&approval)).len(), 1);
        let mut denial = build_decision(&request, OperatorChoiceV1::Deny, "josh", 900)?;
        denial.decided_at = approval.decided_at + chrono::Duration::seconds(1);
        assert!(permit_options(&[approval, denial]).is_empty());
        Ok(())
    }

    #[test]
    fn schedule_rows_report_next_due_and_bad_files() -> anyhow::Result<()> {
        let schedule: aidens_schedule_kit::RecurringScheduleV1 = serde_json::from_str(
            r#"{"schedule_id":"nightly","rule":{"kind":"interval","anchor":"2026-12-01T00:00:00Z","every_seconds":3600}}"#,
        )?;
        let files = vec![
            ScheduleFileV1 {
                file_name: "nightly.json".into(),
                schedule: Ok(schedule),
            },
            ScheduleFileV1 {
                file_name: "broken.json".into(),
                schedule: Err("cannot parse broken.json".into()),
            },
        ];
        let now = DateTime::parse_from_rfc3339("2026-12-18T10:30:00Z")?.with_timezone(&Utc);
        let view = queue_view(
            "/ws/queue",
            "default",
            &QueueReadV1::NotCreated {
                log_path: "/ws/queue/queue.ndjson".into(),
            },
            &files,
            now,
        );
        assert!(matches!(view.state, QueueStateViewV1::NotCreated { .. }));
        let expected = DateTime::parse_from_rfc3339("2026-12-18T11:00:00Z")?.with_timezone(&Utc);
        assert_eq!(view.schedules[0].next_due, Ok(expected));
        assert!(view.schedules[1].next_due.is_err());
        Ok(())
    }
}
