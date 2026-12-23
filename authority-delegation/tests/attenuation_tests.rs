#![allow(clippy::expect_used)]

use authority_delegation::{
    AuthorityLeaseV1, AuthorityValidationError, DelegationBundleV1, DualControlApprovalV1,
};

fn lease() -> AuthorityLeaseV1 {
    AuthorityLeaseV1::new(
        "lease-1",
        "class-1",
        "person:owner",
        "agent:a",
        "repo:x",
        "2026-12-22T00:00:00Z/2026-12-23T00:00:00Z",
        vec!["repo.read".into()],
        vec!["no-network".into()],
        vec![],
        vec!["receipt".into()],
    )
    .expect("lease")
}

fn bundle(rights: &[&str], ceilings: &[&str], further: bool) -> DelegationBundleV1 {
    DelegationBundleV1::new(
        "bundle-1",
        "lease-1",
        rights.iter().map(|r| (*r).to_string()).collect(),
        ceilings.iter().map(|c| (*c).to_string()).collect(),
        vec!["replay".into()],
        further,
    )
    .expect("bundle is well formed on its own")
}

#[test]
fn a_delegation_cannot_widen_its_lease() {
    let err = bundle(&["repo.read", "repo.write"], &["no-network"], false)
        .validate_against_lease(&lease())
        .expect_err("repo.write was never leased");
    assert_eq!(
        err,
        AuthorityValidationError::InvalidState("delegated_rights")
    );
}

#[test]
fn a_delegation_cannot_drop_a_hard_ceiling() {
    let err = bundle(&["repo.read"], &[], false)
        .validate_against_lease(&lease())
        .expect_err("no-network was dropped");
    assert_eq!(
        err,
        AuthorityValidationError::InvalidState("reduced_ceilings")
    );
}

#[test]
fn a_narrowing_delegation_is_accepted() {
    bundle(&["repo.read"], &["no-network", "one-use"], false)
        .validate_against_lease(&lease())
        .expect("narrower is fine");
}

#[test]
fn a_bundle_that_forbids_further_delegation_has_no_children() {
    let parent = bundle(&["repo.read"], &["no-network"], false);
    let err = parent
        .validate_child(&parent.clone())
        .expect_err("further delegation is off");
    assert_eq!(
        err,
        AuthorityValidationError::InvalidState("further_delegation_permitted")
    );
}

#[test]
fn dual_control_needs_two_different_people() {
    let err = DualControlApprovalV1::new(
        "dca-1",
        vec!["person:alice".into(), "person:alice".into()],
        "plan",
        true,
        "2026-12-22T12:00:00Z",
    )
    .expect_err("one person twice");
    assert_eq!(err, AuthorityValidationError::InvalidState("approver_refs"));
}
