//! Approve, deny, or revoke a permit through the framework's own permit
//! contracts.
//!
//! The desktop app never trusts the browser for what is being approved. A
//! decision names only a run directory and a request ID; the request itself
//! is read back from that run's `run-report.json`, the decision is built by
//! `PermitPolicyV1::approve_request_with_expiry` or `deny_request` in
//! `aidens-permit-kit` (a grant scoped to exactly that request, expiring at
//! the configured TTL), and the resulting `ApprovalDecisionV1` (content-derived
//! ID) is appended to the workspace's hash-chained decision log.
//!
//! Atomicity (D-G5): the "is this request still pending?" check and the append
//! run under one exclusive lock via `CanonicalEventLog::append_json_checked`
//! in `aidens-receipts`. Two decisions racing on one request are serialised;
//! the loser observes the winner's record and gets
//! [`DecisionErrorV1::AlreadyDecided`].
//!
//! Revocation is an append-only `PermitRevocationV1` record in the same log
//! (owner: `aidens-permit-kit`). Nothing is rewritten. The owner checks it in
//! `grant_for_context`, so a revoked permit is refused on its next use.
//!
//! Operator identity: `decided_by` is the loopback `--operator` string, not an
//! authenticated identity. This is a documented limitation (D-G5), not changed.

use crate::workspace::{
    load_decisions, load_run, DesktopWorkspaceV1, APPROVAL_DECISION_OWNER, APPROVAL_DECISION_SCHEMA,
};
use aidens_contracts::{ApprovalDecisionV1, ApprovalRequestV1, ArtifactId, RecordIdMaterial};
use aidens_permit_kit::{PermitPolicyV1, PermitRevocationV1};
use aidens_receipts::{CanonicalEventLogEntry, CheckedAppendError};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration, Utc};
use std::fmt;

/// Reason code recorded on a denial made from the desktop app.
pub const DESKTOP_DENY_REASON: &str = "operator-denied-in-desktop-app";
/// Reason recorded on a revocation made from the desktop app.
pub const DESKTOP_REVOKE_REASON: &str = "operator-revoked-in-desktop-app";
/// Schema name of revocation records in the decision log.
pub const PERMIT_REVOCATION_SCHEMA: &str = "PermitRevocationV1";
/// Owner of revocation records (the permit owner, not the desktop).
pub const PERMIT_REVOCATION_OWNER: &str = "aidens-permit-kit";

/// Where one approval request stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalStatusV1 {
    Pending,
    Approved {
        decision_id: ArtifactId,
        permit_id: ArtifactId,
        decided_by: String,
    },
    Denied {
        decision_id: ArtifactId,
        decided_by: String,
    },
}

impl ApprovalStatusV1 {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved { .. } => "approved",
            Self::Denied { .. } => "denied",
        }
    }
}

/// Status of `request` given every decision seen so far (in the run's own
/// report and in the workspace decision log). The latest decision wins, so a
/// later denial after an approval reads as denied.
pub fn status_for(
    request: &ApprovalRequestV1,
    decisions: &[ApprovalDecisionV1],
) -> ApprovalStatusV1 {
    let latest = decisions
        .iter()
        .filter(|decision| decision.request_id == request.request_id)
        .max_by_key(|decision| decision.decided_at);
    match latest {
        None => ApprovalStatusV1::Pending,
        Some(decision) => match (&decision.permit_grant, decision.approved) {
            (Some(grant), true) => ApprovalStatusV1::Approved {
                decision_id: decision.decision_id.clone(),
                permit_id: grant.permit_id.clone(),
                decided_by: decision.decided_by.clone(),
            },
            _ => ApprovalStatusV1::Denied {
                decision_id: decision.decision_id.clone(),
                decided_by: decision.decided_by.clone(),
            },
        },
    }
}

/// The operator's choice on one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorChoiceV1 {
    Approve,
    Deny,
}

/// Typed failures of a desktop decision or revocation. The HTTP layer maps
/// [`DecisionErrorV1::AlreadyDecided`] and [`DecisionErrorV1::AlreadyRevoked`]
/// to 409 Conflict.
#[derive(Debug)]
pub enum DecisionErrorV1 {
    /// The request already has a decision (approve, or deny, by anyone).
    AlreadyDecided { decision_id: String },
    /// The permit already has a revocation record.
    AlreadyRevoked { permit_id: String },
    /// Revoke asked for a request that has no approved permit.
    NotApproved { request_id: String },
    /// No such run or request.
    NotFound(String),
    /// The input is unusable (wrong content ID, bad TTL, unnamed operator).
    Invalid(String),
    /// Reading or writing the owner stores failed.
    Store(anyhow::Error),
}

impl fmt::Display for DecisionErrorV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyDecided { decision_id } => {
                write!(f, "approval request is already decided ({decision_id})")
            }
            Self::AlreadyRevoked { permit_id } => {
                write!(f, "permit {permit_id} is already revoked")
            }
            Self::NotApproved { request_id } => {
                write!(
                    f,
                    "approval request {request_id} has no approved permit to revoke"
                )
            }
            Self::NotFound(what) => write!(f, "not found: {what}"),
            Self::Invalid(why) => write!(f, "invalid: {why}"),
            Self::Store(error) => write!(f, "store error: {error:#}"),
        }
    }
}

impl std::error::Error for DecisionErrorV1 {}

impl From<anyhow::Error> for DecisionErrorV1 {
    fn from(error: anyhow::Error) -> Self {
        Self::Store(error)
    }
}

impl From<aidens_receipts::CanonicalEventLogError> for DecisionErrorV1 {
    fn from(error: aidens_receipts::CanonicalEventLogError) -> Self {
        Self::Store(anyhow!("approval decision log: {error}"))
    }
}

/// Build the decision for `request` without recording it. Both choices go
/// through `PermitPolicyV1`: approval grants exactly the request's tool, risk
/// class and sandbox root (no wildcard, no wider scope), expiring `ttl_seconds`
/// from now (D-G4 owner expiry; enforced by `matches_scope`).
pub fn build_decision(
    request: &ApprovalRequestV1,
    choice: OperatorChoiceV1,
    operator: &str,
    ttl_seconds: i64,
) -> Result<ApprovalDecisionV1> {
    if operator.trim().is_empty() {
        bail!("an approval decision needs a named operator");
    }
    let policy = PermitPolicyV1::default();
    match choice {
        OperatorChoiceV1::Deny => {
            Ok(policy.deny_request(request.request_id.clone(), operator, DESKTOP_DENY_REASON))
        }
        OperatorChoiceV1::Approve => {
            if ttl_seconds <= 0 {
                bail!("the permit TTL must be a positive number of seconds");
            }
            let expires_at = Utc::now() + Duration::seconds(ttl_seconds);
            Ok(policy.approve_request_with_expiry(request, operator, expires_at)?)
        }
    }
}

/// Decisions recorded in the decision log (schema-filtered, digest-checked).
fn decisions_in(records: &[CanonicalEventLogEntry]) -> Vec<ApprovalDecisionV1> {
    records
        .iter()
        .filter(|entry| entry.schema_name == APPROVAL_DECISION_SCHEMA && entry.verify_digest())
        .filter_map(|entry| serde_json::from_value(entry.body.clone()).ok())
        .collect()
}

/// Revocation records in the decision log, digest-checked.
pub fn load_revocations(workspace: &DesktopWorkspaceV1) -> Result<Vec<PermitRevocationV1>> {
    let log = workspace.decision_log()?;
    let records = log
        .list_records()
        .context("failed to read the approval decision log")?;
    Ok(records
        .iter()
        .filter(|entry| entry.schema_name == PERMIT_REVOCATION_SCHEMA && entry.verify_digest())
        .filter_map(|entry| serde_json::from_value(entry.body.clone()).ok())
        .collect())
}

/// Read the request back from the run, decide it, and append the decision to
/// the workspace decision log. Atomic: check and append share one lock.
pub fn decide_and_record(
    workspace: &DesktopWorkspaceV1,
    run_dir_name: &str,
    request_id: &str,
    choice: OperatorChoiceV1,
    operator: &str,
    ttl_seconds: i64,
) -> Result<ApprovalDecisionV1, DecisionErrorV1> {
    let run = load_run(workspace, run_dir_name)?;
    let report = run
        .report
        .map_err(|error| anyhow!("cannot read the run report: {error}"))?;
    let request = report
        .approval_requests
        .iter()
        .find(|request| request.request_id.as_str() == request_id)
        .ok_or_else(|| {
            DecisionErrorV1::NotFound(format!(
                "approval request {request_id} in run {run_dir_name}"
            ))
        })?;
    if request.content_request_id() != request.request_id {
        return Err(DecisionErrorV1::Invalid(format!(
            "approval request {request_id} does not match its own content"
        )));
    }
    let report_decisions = report.approval_decisions.clone();
    let log = workspace.decision_log()?;
    let mut built: Option<ApprovalDecisionV1> = None;
    let appended = log.append_json_checked(
        APPROVAL_DECISION_OWNER,
        APPROVAL_DECISION_SCHEMA,
        |records| {
            let mut known = report_decisions.clone();
            known.extend(decisions_in(records));
            match status_for(request, &known) {
                ApprovalStatusV1::Pending => {}
                ApprovalStatusV1::Approved { decision_id, .. }
                | ApprovalStatusV1::Denied { decision_id, .. } => {
                    return Err(DecisionErrorV1::AlreadyDecided {
                        decision_id: decision_id.as_str().to_string(),
                    });
                }
            }
            let decision = build_decision(request, choice, operator, ttl_seconds)
                .map_err(|error| DecisionErrorV1::Invalid(format!("{error:#}")))?;
            let body = serde_json::to_value(&decision)
                .map_err(|error| DecisionErrorV1::Store(anyhow!("failed to encode: {error}")))?;
            let id = decision.decision_id.as_str().to_string();
            built = Some(decision);
            Ok((id, body))
        },
    );
    match appended {
        Ok(_) => built.ok_or_else(|| {
            DecisionErrorV1::Store(anyhow!("decision built but not returned (internal)"))
        }),
        Err(CheckedAppendError::Refused(error)) => Err(error),
        Err(CheckedAppendError::Log(error)) => Err(DecisionErrorV1::Store(anyhow!(
            "failed to record the decision: {error}"
        ))),
    }
}

/// Revoke the approved permit for `request_id` in `run_dir_name`. Appends an
/// owner `PermitRevocationV1` record under the same lock as the duplicate
/// check, so a permit is revoked at most once. Never rewrites the grant.
pub fn revoke_and_record(
    workspace: &DesktopWorkspaceV1,
    run_dir_name: &str,
    request_id: &str,
    revoked_by: &str,
) -> Result<PermitRevocationV1, DecisionErrorV1> {
    if revoked_by.trim().is_empty() {
        return Err(DecisionErrorV1::Invalid(
            "a revocation needs a named operator".into(),
        ));
    }
    let run = load_run(workspace, run_dir_name)?;
    let report = run
        .report
        .map_err(|error| anyhow!("cannot read the run report: {error}"))?;
    let request = report
        .approval_requests
        .iter()
        .find(|request| request.request_id.as_str() == request_id)
        .ok_or_else(|| {
            DecisionErrorV1::NotFound(format!(
                "approval request {request_id} in run {run_dir_name}"
            ))
        })?;
    let log = workspace.decision_log()?;
    let mut known = report.approval_decisions.clone();
    known.extend(decisions_in(&log.list_records()?));
    let (permit_id, grant) = match status_for(request, &known) {
        ApprovalStatusV1::Approved {
            decision_id,
            permit_id,
            ..
        } => {
            let grant = known
                .iter()
                .find(|decision| decision.decision_id == decision_id)
                .and_then(|decision| decision.permit_grant.clone())
                .ok_or_else(|| {
                    DecisionErrorV1::Store(anyhow!("approved decision carries no grant"))
                })?;
            (permit_id, grant)
        }
        _ => {
            return Err(DecisionErrorV1::NotApproved {
                request_id: request_id.to_string(),
            })
        }
    };
    let now: DateTime<Utc> = Utc::now();
    let revocation = PermitRevocationV1::for_grant(&grant, revoked_by, DESKTOP_REVOKE_REASON, now);
    let receipt_id = RecordIdMaterial::new("permit-revocation")
        .part(permit_id.as_str())
        .part(now.to_rfc3339())
        .id()
        .as_str()
        .to_string();
    let body = serde_json::to_value(&revocation)
        .map_err(|error| DecisionErrorV1::Store(anyhow!("failed to encode: {error}")))?;
    let appended = log.append_json_checked(
        PERMIT_REVOCATION_OWNER,
        PERMIT_REVOCATION_SCHEMA,
        |records| {
            let already = records.iter().any(|entry| {
                entry.schema_name == PERMIT_REVOCATION_SCHEMA
                    && entry.body.get("permit_id").and_then(|value| value.as_str())
                        == Some(permit_id.as_str())
            });
            if already {
                return Err(DecisionErrorV1::AlreadyRevoked {
                    permit_id: permit_id.as_str().to_string(),
                });
            }
            Ok((receipt_id.clone(), body.clone()))
        },
    );
    match appended {
        Ok(_) => Ok(revocation),
        Err(CheckedAppendError::Refused(error)) => Err(error),
        Err(CheckedAppendError::Log(error)) => Err(DecisionErrorV1::Store(anyhow!(
            "failed to record the revocation: {error}"
        ))),
    }
}

/// Approved decisions by ID, for handing to a new run as its permits.
/// Unknown IDs and denials are errors, not skipped.
pub fn approved_decisions(
    workspace: &DesktopWorkspaceV1,
    decision_ids: &[String],
) -> Result<Vec<ApprovalDecisionV1>> {
    let log = load_decisions(workspace)?;
    if !log.chain_verified {
        bail!("the approval decision log failed its chain check; refusing to use its permits");
    }
    decision_ids
        .iter()
        .map(|id| {
            let decision = log
                .decisions
                .iter()
                .find(|decision| decision.decision_id.as_str() == id)
                .ok_or_else(|| anyhow!("no recorded approval decision {id}"))?;
            if !decision.approved || decision.permit_grant.is_none() {
                bail!("decision {id} is a denial and grants nothing");
            }
            if decision_superseded(decision, &log.decisions) {
                bail!("decision {id} was superseded by a later denial");
            }
            Ok(decision.clone())
        })
        .collect()
}

fn decision_superseded(decision: &ApprovalDecisionV1, all: &[ApprovalDecisionV1]) -> bool {
    all.iter().any(|other| {
        other.request_id == decision.request_id
            && other.decided_at > decision.decided_at
            && !other.approved
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidens_contracts::CanonicalToolSideEffectClass;

    fn request() -> ApprovalRequestV1 {
        ApprovalRequestV1::scoped(
            "aidens:patch-apply:1",
            CanonicalToolSideEffectClass::Write,
            "/ws/agents/a/sandbox",
            "side-effect tool requires explicit scoped permit",
        )
    }

    #[test]
    fn approval_grants_exactly_the_requested_tool_and_sandbox() -> Result<()> {
        let request = request();
        let decision = build_decision(&request, OperatorChoiceV1::Approve, "josh", 900)?;
        assert!(decision.approved);
        assert_eq!(decision.request_id, request.request_id);
        let grant = decision
            .permit_grant
            .ok_or_else(|| anyhow!("approval must carry a grant"))?;
        assert_eq!(grant.tool_id, request.tool_id);
        assert_eq!(grant.sandbox_root, request.sandbox_root);
        assert_eq!(grant.risk_class, request.risk_class);
        assert_eq!(grant.granted_by, "josh");
        assert_ne!(grant.tool_id, "*");
        Ok(())
    }

    #[test]
    fn approval_carries_the_configured_ttl_as_expiry() -> Result<()> {
        let decision = build_decision(&request(), OperatorChoiceV1::Approve, "josh", 120)?;
        let grant = decision
            .permit_grant
            .ok_or_else(|| anyhow!("approval must carry a grant"))?;
        let expires = grant
            .expires_at
            .ok_or_else(|| anyhow!("desktop approval must expire"))?;
        let ttl = (expires - Utc::now()).num_seconds();
        assert!((110..=120).contains(&ttl), "ttl was {ttl}");
        Ok(())
    }

    #[test]
    fn a_non_positive_ttl_is_refused() {
        assert!(build_decision(&request(), OperatorChoiceV1::Approve, "josh", 0).is_err());
        assert!(build_decision(&request(), OperatorChoiceV1::Approve, "josh", -5).is_err());
    }

    #[test]
    fn decision_ids_are_content_derived() -> Result<()> {
        let request = request();
        let first = build_decision(&request, OperatorChoiceV1::Deny, "josh", 900)?;
        let second = build_decision(&request, OperatorChoiceV1::Deny, "josh", 900)?;
        assert_eq!(first.decision_id, second.decision_id);
        let other_operator = build_decision(&request, OperatorChoiceV1::Deny, "sam", 900)?;
        assert_ne!(first.decision_id, other_operator.decision_id);
        assert!(!first.approved);
        assert!(first.permit_grant.is_none());
        Ok(())
    }

    #[test]
    fn decisions_need_a_named_operator_and_tool() {
        let request = request();
        assert!(build_decision(&request, OperatorChoiceV1::Approve, " ", 900).is_err());
        let mut wildcard = request.clone();
        wildcard.tool_id = "*".into();
        assert!(build_decision(&wildcard, OperatorChoiceV1::Approve, "josh", 900).is_err());
    }

    #[test]
    fn latest_decision_sets_the_status() -> Result<()> {
        let request = request();
        assert_eq!(status_for(&request, &[]), ApprovalStatusV1::Pending);
        let approval = build_decision(&request, OperatorChoiceV1::Approve, "josh", 900)?;
        assert_eq!(
            status_for(&request, std::slice::from_ref(&approval)).label(),
            "approved"
        );
        let mut denial = build_decision(&request, OperatorChoiceV1::Deny, "josh", 900)?;
        denial.decided_at = approval.decided_at + chrono::Duration::seconds(1);
        assert_eq!(status_for(&request, &[approval, denial]).label(), "denied");
        Ok(())
    }
}
