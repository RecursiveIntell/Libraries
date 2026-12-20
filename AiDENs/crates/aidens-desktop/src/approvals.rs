//! Approve or deny an approval request through the framework's own permit
//! contracts.
//!
//! The desktop app never trusts the browser for what is being approved. A
//! decision names only a run directory and a request ID; the request itself
//! is read back from that run's `run-report.json`, the decision is built by
//! `PermitPolicyV1::approve_request` or `deny_request` in `aidens-permit-kit`
//! (a grant scoped to exactly that request), and the resulting
//! `ApprovalDecisionV1` (content-derived ID) is appended to the workspace's
//! hash-chained decision log. A later run gets the grant by passing the
//! decision as `--permit-json`, the same path `aidens-cli permit approve`
//! feeds.

use crate::workspace::{
    load_decisions, load_run, DesktopWorkspaceV1, APPROVAL_DECISION_OWNER, APPROVAL_DECISION_SCHEMA,
};
use aidens_contracts::{ApprovalDecisionV1, ApprovalRequestV1, ArtifactId};
use aidens_permit_kit::PermitPolicyV1;
use anyhow::{anyhow, bail, Context, Result};

/// Reason code recorded on a denial made from the desktop app.
pub const DESKTOP_DENY_REASON: &str = "operator-denied-in-desktop-app";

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

/// Build the decision for `request` without recording it. Both choices go
/// through `PermitPolicyV1`: approval grants exactly the request's tool, risk
/// class and sandbox root (no wildcard, no wider scope).
pub fn build_decision(
    request: &ApprovalRequestV1,
    choice: OperatorChoiceV1,
    operator: &str,
) -> Result<ApprovalDecisionV1> {
    if operator.trim().is_empty() {
        bail!("an approval decision needs a named operator");
    }
    let policy = PermitPolicyV1::default();
    match choice {
        OperatorChoiceV1::Deny => {
            Ok(policy.deny_request(request.request_id.clone(), operator, DESKTOP_DENY_REASON))
        }
        OperatorChoiceV1::Approve => Ok(policy.approve_request(request, operator)?),
    }
}

/// Read the request back from the run, decide it, and append the decision to
/// the workspace decision log. Refuses a request that is already decided.
pub fn decide_and_record(
    workspace: &DesktopWorkspaceV1,
    run_dir_name: &str,
    request_id: &str,
    choice: OperatorChoiceV1,
    operator: &str,
) -> Result<ApprovalDecisionV1> {
    let run = load_run(workspace, run_dir_name)?;
    let report = run
        .report
        .map_err(|error| anyhow!("cannot read the run report: {error}"))?;
    let request = report
        .approval_requests
        .iter()
        .find(|request| request.request_id.as_str() == request_id)
        .ok_or_else(|| anyhow!("no approval request {request_id} in run {run_dir_name}"))?;
    if request.content_request_id() != request.request_id {
        bail!(
            "approval request {request_id} does not match its own content; refusing to decide it"
        );
    }
    let mut known = report.approval_decisions.clone();
    known.extend(load_decisions(workspace)?.decisions);
    if status_for(request, &known) != ApprovalStatusV1::Pending {
        bail!("approval request {request_id} is already decided");
    }
    let decision = build_decision(request, choice, operator)?;
    let body = serde_json::to_value(&decision).context("failed to encode the decision")?;
    workspace
        .decision_log()?
        .append_json(
            APPROVAL_DECISION_OWNER,
            APPROVAL_DECISION_SCHEMA,
            decision.decision_id.as_str(),
            body,
        )
        .context("failed to record the decision")?;
    Ok(decision)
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
        let decision = build_decision(&request, OperatorChoiceV1::Approve, "josh")?;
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
    fn decision_ids_are_content_derived() -> Result<()> {
        let request = request();
        let first = build_decision(&request, OperatorChoiceV1::Approve, "josh")?;
        let second = build_decision(&request, OperatorChoiceV1::Approve, "josh")?;
        assert_eq!(first.decision_id, second.decision_id);
        let other_operator = build_decision(&request, OperatorChoiceV1::Approve, "sam")?;
        assert_ne!(first.decision_id, other_operator.decision_id);
        let denial = build_decision(&request, OperatorChoiceV1::Deny, "josh")?;
        assert_ne!(first.decision_id, denial.decision_id);
        assert!(!denial.approved);
        assert!(denial.permit_grant.is_none());
        Ok(())
    }

    #[test]
    fn decisions_need_a_named_operator_and_tool() {
        let request = request();
        assert!(build_decision(&request, OperatorChoiceV1::Approve, " ").is_err());
        let mut wildcard = request.clone();
        wildcard.tool_id = "*".into();
        assert!(build_decision(&wildcard, OperatorChoiceV1::Approve, "josh").is_err());
    }

    #[test]
    fn latest_decision_sets_the_status() -> Result<()> {
        let request = request();
        assert_eq!(status_for(&request, &[]), ApprovalStatusV1::Pending);
        let approval = build_decision(&request, OperatorChoiceV1::Approve, "josh")?;
        assert_eq!(
            status_for(&request, std::slice::from_ref(&approval)).label(),
            "approved"
        );
        let mut denial = build_decision(&request, OperatorChoiceV1::Deny, "josh")?;
        denial.decided_at = approval.decided_at + chrono::Duration::seconds(1);
        assert_eq!(status_for(&request, &[approval, denial]).label(), "denied");
        Ok(())
    }
}
