//! Permit lifecycle witnesses (W-G4): scope escalation, expiry, revocation,
//! and replay semantics. A grant is multi-use within its declared scope until
//! it expires or is revoked; it is not single-use.

use super::*;
use aidens_contracts::{ArtifactId, CanonicalToolSideEffectClass, PermitGrantV1};
use chrono::{Duration, Utc};

const SEARCH_TOOL: &str = "aidens:web-search:1";
const FETCH_TOOL: &str = "aidens:web-fetch:1";
const ORIGIN: &str = "https://api.keenable.ai";

fn analysis_context(tool_id: &str, sandbox_root: &str) -> PermitCheckContextV1 {
    PermitCheckContextV1::new(
        tool_id,
        CanonicalToolSideEffectClass::Analysis,
        sandbox_root,
    )
}

fn search_request() -> ApprovalRequestV1 {
    ApprovalRequestV1::scoped(
        SEARCH_TOOL,
        CanonicalToolSideEffectClass::Analysis,
        ORIGIN,
        "web call requires explicit scoped permit",
    )
}

#[test]
fn default_approval_expires_fifteen_minutes_after_grant() {
    let decision = PermitPolicyV1::default()
        .approve_request(&search_request(), "operator")
        .expect("approve");
    let grant = decision.permit_grant.expect("approved grant");
    let expires_at = grant
        .expires_at
        .expect("CLI and desktop approvals must carry a bounded expiry");
    assert_eq!(expires_at - grant.granted_at, Duration::minutes(15));
    assert_eq!(DEFAULT_APPROVAL_TTL_SECONDS, 15 * 60);
}

#[test]
fn explicit_approval_expiry_overrides_the_default() {
    let expires_at = Utc::now() + Duration::hours(2);
    let decision = PermitPolicyV1::default()
        .approve_request_with_expiry(&search_request(), "operator", expires_at)
        .expect("approve with explicit expiry");
    let grant = decision.permit_grant.expect("approved grant");
    assert_eq!(grant.expires_at, Some(expires_at));
}

#[test]
fn approval_with_expiry_not_in_future_is_refused() {
    let past = Utc::now() - Duration::seconds(1);
    assert_eq!(
        PermitPolicyV1::default().approve_request_with_expiry(&search_request(), "operator", past),
        Err(PermitApprovalError::ExpiryNotInFuture)
    );
}

#[test]
fn unexpired_grant_is_allowed_and_expired_grant_is_denied() {
    let ctx = analysis_context(SEARCH_TOOL, ORIGIN);

    let mut live = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    );
    live.expires_at = Some(Utc::now() + Duration::hours(1));
    let live_policy = PermitPolicyV1::default().with_grant(live);
    assert_eq!(
        live_policy.decision_for_context(&ctx),
        PermitDecisionV1::Allow
    );

    let mut expired = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    );
    expired.expires_at = Some(Utc::now() - Duration::seconds(1));
    let expired_policy = PermitPolicyV1::default().with_grant(expired);
    assert_eq!(
        expired_policy.decision_for_context(&ctx),
        PermitDecisionV1::RequiresApproval
    );
    assert!(expired_policy
        .permit_use_receipt_for_context(&ctx)
        .is_none());
}

#[test]
fn revoked_grant_is_denied_and_the_revocation_record_is_kept() {
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    );
    let revocation =
        PermitRevocationV1::for_grant(&grant, "operator", "operator-revoked", Utc::now());
    let policy = PermitPolicyV1::default()
        .with_grant(grant.clone())
        .with_revocation(revocation.clone());
    let ctx = analysis_context(SEARCH_TOOL, ORIGIN);
    assert_eq!(
        policy.decision_for_context(&ctx),
        PermitDecisionV1::RequiresApproval
    );
    assert!(policy.permit_use_receipt_for_context(&ctx).is_none());
    assert_eq!(policy.revocations(), std::slice::from_ref(&revocation));
}

#[test]
fn revoking_one_grant_does_not_revoke_another_grant() {
    let search = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    );
    let fetch = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        FETCH_TOOL,
        ORIGIN,
        "operator",
    );
    let revocation =
        PermitRevocationV1::for_grant(&search, "operator", "operator-revoked", Utc::now());
    let policy = PermitPolicyV1::default()
        .with_grant(search)
        .with_grant(fetch)
        .with_revocation(revocation);
    assert_eq!(
        policy.decision_for_context(&analysis_context(SEARCH_TOOL, ORIGIN)),
        PermitDecisionV1::RequiresApproval
    );
    assert_eq!(
        policy.decision_for_context(&analysis_context(FETCH_TOOL, ORIGIN)),
        PermitDecisionV1::Allow
    );
}

#[test]
fn reapproving_a_revoked_scope_stays_denied_because_permit_id_is_content_derived() {
    // Content-derived permit IDs exclude timestamps, so a re-approval of the
    // same tool, origin and operator yields the same permit_id. The revocation
    // still matches it. A new grant needs a different scope or operator.
    let first = PermitPolicyV1::default()
        .approve_request(&search_request(), "operator")
        .expect("first approve")
        .permit_grant
        .expect("grant");
    let revocation = PermitRevocationV1::for_grant(&first, "operator", "rotate", Utc::now());
    let second = PermitPolicyV1::default()
        .approve_request(&search_request(), "operator")
        .expect("second approve")
        .permit_grant
        .expect("grant");
    assert_eq!(first.permit_id, second.permit_id);
    let policy = PermitPolicyV1::default()
        .with_grant(second)
        .with_revocation(revocation);
    assert_eq!(
        policy.decision_for_context(&analysis_context(SEARCH_TOOL, ORIGIN)),
        PermitDecisionV1::RequiresApproval
    );
}

#[test]
fn grant_does_not_cover_another_tool_another_origin_or_another_run() {
    let grant = PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    );
    let mut run_scoped = grant.clone();
    run_scoped.run_id = Some(ArtifactId::new("run:a"));
    let policy = PermitPolicyV1::default().with_grant(grant);
    assert_eq!(
        policy.decision_for_context(&analysis_context(SEARCH_TOOL, ORIGIN)),
        PermitDecisionV1::Allow
    );
    assert_eq!(
        policy.decision_for_context(&analysis_context(FETCH_TOOL, ORIGIN)),
        PermitDecisionV1::RequiresApproval,
        "same risk class, different tool must not be covered"
    );
    assert_eq!(
        policy.decision_for_context(&analysis_context(SEARCH_TOOL, "https://evil.example")),
        PermitDecisionV1::RequiresApproval,
        "different origin must not be covered"
    );

    let run_policy = PermitPolicyV1::default().with_grant(run_scoped);
    let run_a =
        PermitCheckContextV1::new(SEARCH_TOOL, CanonicalToolSideEffectClass::Analysis, ORIGIN)
            .with_run_attempt(Some(ArtifactId::new("run:a")), None);
    let run_b =
        PermitCheckContextV1::new(SEARCH_TOOL, CanonicalToolSideEffectClass::Analysis, ORIGIN)
            .with_run_attempt(Some(ArtifactId::new("run:b")), None);
    assert_eq!(
        run_policy.decision_for_context(&run_a),
        PermitDecisionV1::Allow
    );
    assert_eq!(
        run_policy.decision_for_context(&run_b),
        PermitDecisionV1::RequiresApproval,
        "run-scoped grant must not cover another run"
    );
}

#[test]
fn grant_is_reusable_within_scope_until_expiry_not_single_use() {
    let policy = PermitPolicyV1::default().with_grant(PermitGrantV1::scoped(
        CanonicalToolSideEffectClass::Analysis,
        SEARCH_TOOL,
        ORIGIN,
        "operator",
    ));
    let ctx = analysis_context(SEARCH_TOOL, ORIGIN);
    for _ in 0..3 {
        assert_eq!(policy.decision_for_context(&ctx), PermitDecisionV1::Allow);
        let receipt = policy
            .permit_use_receipt_for_context(&ctx)
            .expect("each use emits a use receipt");
        assert!(receipt.allowed);
    }
}
