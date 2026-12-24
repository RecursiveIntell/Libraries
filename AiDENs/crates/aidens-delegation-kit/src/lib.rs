//! Thin delegation facade over the canonical `authority-delegation` artifacts.
//!
//! Phase 02 removed the local duplicate attestation and settlement artifact
//! types from `aidens-contracts`; this crate no longer carries any delegation
//! artifact of its own. It wires AiDENs to the canonical owner instead:
//!
//! - every artifact is validated by `authority-delegation` itself;
//! - AiDENs only checks that the supplied artifacts refer to each other
//!   (class -> lease -> bundle -> chain), that the chain is still valid and not
//!   revoked, that the delegation depth stays inside the capability class, and
//!   that the requested effect family was granted;
//! - the outcome is a display/report artifact. It is not authority truth and
//!   never replaces the canonical lease, bundle, chain or revocation.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod canonical_stack {
    pub use authority_delegation::{
        ActingOnBehalfReceiptV1, AuthorityChainV1, AuthorityChainValidityStateV1, AuthorityLeaseV1,
        AuthorityValidationError, CapabilityClassV1, DelegationBundleV1, DelegationRevocationV1,
    };
}

use canonical_stack::{
    AuthorityChainV1, AuthorityChainValidityStateV1, AuthorityLeaseV1, AuthorityValidationError,
    CapabilityClassV1, DelegationBundleV1, DelegationRevocationV1,
};

pub const DELEGATION_CHECK_REPORT_V1_SCHEMA: &str = "AiDENsDelegationCheckReportV1";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DelegationError {
    #[error("canonical authority-delegation artifact {artifact} failed validation: {source}")]
    CanonicalValidation {
        artifact: &'static str,
        #[source]
        source: AuthorityValidationError,
    },
    #[error("requested effect family must not be empty")]
    EmptyEffectFamily,
}

/// The canonical artifacts that together describe one delegated grant.
#[derive(Debug, Clone, Copy)]
pub struct DelegationGrantRefs<'a> {
    pub capability_class: &'a CapabilityClassV1,
    pub lease: &'a AuthorityLeaseV1,
    pub bundle: &'a DelegationBundleV1,
    pub chain: &'a AuthorityChainV1,
    /// Revocations known to the caller. AiDENs does not own revocation state;
    /// it only applies what the canonical owner supplied.
    pub revocations: &'a [DelegationRevocationV1],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DelegationCheckOutcomeV1 {
    /// The grant covers the requested effect family. Execution still needs its
    /// own permit and receipts.
    WithinGrant,
    /// The grant does not cover the request; `reason_codes` says why.
    Refused,
}

/// AiDENs-local report of one delegation check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationCheckReportV1 {
    pub schema: String,
    pub outcome: DelegationCheckOutcomeV1,
    pub requested_effect_family: String,
    pub delegation_depth: usize,
    pub capability_class_id: String,
    pub authority_lease_id: String,
    pub delegation_bundle_id: String,
    pub authority_chain_id: String,
    pub reason_codes: Vec<String>,
    pub canonical_owner: String,
    pub local_truth_store: bool,
}

impl DelegationCheckReportV1 {
    pub fn within_grant(&self) -> bool {
        self.outcome == DelegationCheckOutcomeV1::WithinGrant
    }
}

/// Stateless gate that checks a delegated grant against the canonical owner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CanonicalDelegationGate;

impl CanonicalDelegationGate {
    /// Check whether `grant` lets its grantee perform `effect_family`.
    ///
    /// Malformed canonical artifacts are errors, not refusals: AiDENs must not
    /// turn a validation failure into an ordinary "no" that hides the defect.
    pub fn check(
        &self,
        grant: DelegationGrantRefs<'_>,
        effect_family: &str,
    ) -> Result<DelegationCheckReportV1, DelegationError> {
        let effect_family = effect_family.trim();
        if effect_family.is_empty() {
            return Err(DelegationError::EmptyEffectFamily);
        }
        validate("CapabilityClassV1", grant.capability_class.validate())?;
        validate("AuthorityLeaseV1", grant.lease.validate())?;
        validate("DelegationBundleV1", grant.bundle.validate())?;
        validate("AuthorityChainV1", grant.chain.validate())?;
        for revocation in grant.revocations {
            validate("DelegationRevocationV1", revocation.validate())?;
        }

        let mut reason_codes = Vec::new();
        if grant.lease.capability_class_id != grant.capability_class.capability_class_id {
            reason_codes.push("lease-capability-class-mismatch".to_string());
        }
        if grant.bundle.authority_lease_id != grant.lease.authority_lease_id {
            reason_codes.push("bundle-lease-mismatch".to_string());
        }
        match grant.chain.current_validity_state {
            AuthorityChainValidityStateV1::Valid => {}
            AuthorityChainValidityStateV1::Expired => {
                reason_codes.push("authority-chain-expired".to_string())
            }
            AuthorityChainValidityStateV1::Revoked => {
                reason_codes.push("authority-chain-revoked".to_string())
            }
        }
        if grant.revocations.iter().any(|revocation| {
            revocation.authority_lease_id == grant.lease.authority_lease_id
                || revocation.supersedes_authority_chain_id == grant.chain.authority_chain_id
        }) {
            reason_codes.push("delegation-revoked".to_string());
        }

        // The canonical owner decides whether each link only narrows the one
        // above it; a dropped hard ceiling or an added right is a refusal.
        if grant
            .lease
            .validate_against_class(grant.capability_class)
            .is_err()
        {
            reason_codes.push("lease-exceeds-capability-class".to_string());
        }
        if grant.bundle.validate_against_lease(grant.lease).is_err() {
            reason_codes.push("bundle-exceeds-lease".to_string());
        }
        if !grant
            .chain
            .delegated_principals
            .contains(&grant.lease.grantee)
            && !grant
                .chain
                .external_principals
                .contains(&grant.lease.grantee)
        {
            reason_codes.push("lease-grantee-not-in-chain".to_string());
        }

        let delegation_depth = grant.chain.delegated_principals.len();
        if delegation_depth > 1 && !grant.bundle.further_delegation_permitted {
            reason_codes.push("further-delegation-not-permitted".to_string());
        }
        // A negative ceiling is rejected by the canonical validator above.
        let max_depth = usize::try_from(grant.capability_class.max_delegation_depth).unwrap_or(0);
        if delegation_depth > max_depth {
            reason_codes.push("delegation-depth-exceeds-capability-class".to_string());
        }
        if !grant
            .capability_class
            .governed_effect_families
            .iter()
            .any(|family| family == effect_family)
        {
            reason_codes.push("effect-family-not-governed-by-capability-class".to_string());
        }
        if !grant
            .lease
            .allowed_effect_families
            .iter()
            .any(|family| family == effect_family)
        {
            reason_codes.push("effect-family-not-allowed-by-lease".to_string());
        }
        if !grant
            .bundle
            .delegated_rights
            .iter()
            .any(|right| right == effect_family)
        {
            reason_codes.push("effect-family-not-delegated-by-bundle".to_string());
        }

        let outcome = if reason_codes.is_empty() {
            reason_codes.push("within-canonical-grant".to_string());
            DelegationCheckOutcomeV1::WithinGrant
        } else {
            DelegationCheckOutcomeV1::Refused
        };
        Ok(DelegationCheckReportV1 {
            schema: DELEGATION_CHECK_REPORT_V1_SCHEMA.to_string(),
            outcome,
            requested_effect_family: effect_family.to_string(),
            delegation_depth,
            capability_class_id: grant.capability_class.capability_class_id.clone(),
            authority_lease_id: grant.lease.authority_lease_id.clone(),
            delegation_bundle_id: grant.bundle.delegation_bundle_id.clone(),
            authority_chain_id: grant.chain.authority_chain_id.clone(),
            reason_codes,
            canonical_owner: "authority-delegation".to_string(),
            local_truth_store: false,
        })
    }
}

fn validate(
    artifact: &'static str,
    result: Result<(), AuthorityValidationError>,
) -> Result<(), DelegationError> {
    result.map_err(|source| DelegationError::CanonicalValidation { artifact, source })
}

/// Status surface kept for doctor reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationKitStatus {
    pub enabled: bool,
    pub note: String,
}

impl Default for DelegationKitStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            note: "delegation checks delegate validation to authority-delegation; AiDENs keeps no local delegation truth".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::canonical_stack::*;
    use super::*;
    use authority_delegation::{CapabilityBlastRadiusCeilingV1, CapabilityDisclosureCeilingV1};

    struct Fixture {
        class: CapabilityClassV1,
        lease: AuthorityLeaseV1,
        bundle: DelegationBundleV1,
        chain: AuthorityChainV1,
    }

    fn fixture() -> Fixture {
        let class = CapabilityClassV1::new(
            "capability-class:repo-write",
            vec!["repo.write".into(), "repo.read".into()],
            CapabilityBlastRadiusCeilingV1::SingleService,
            CapabilityDisclosureCeilingV1::Internal,
            "code-review",
            false,
            1,
        )
        .unwrap();
        let lease = AuthorityLeaseV1::new(
            "lease:alice-to-agent",
            "capability-class:repo-write",
            "principal:alice",
            "principal:agent",
            "repo:libraries",
            "2026-12-17T00:00:00Z/2026-12-18T00:00:00Z",
            vec!["repo.write".into(), "repo.read".into()],
            vec!["no-force-push".into()],
            vec!["owner-revokes".into()],
            vec!["acting-on-behalf-receipt".into()],
        )
        .unwrap();
        let bundle = DelegationBundleV1::new(
            "bundle:agent-write",
            "lease:alice-to-agent",
            vec!["repo.write".into()],
            vec!["no-force-push".into()],
            vec!["replay-with-lease".into()],
            false,
        )
        .unwrap();
        let chain = AuthorityChainV1::new(
            "chain:alice-agent",
            "principal:alice",
            vec!["principal:agent".into()],
            vec![],
            vec!["approval:alice-1".into()],
            AuthorityChainValidityStateV1::Valid,
        )
        .unwrap();
        Fixture {
            class,
            lease,
            bundle,
            chain,
        }
    }

    fn refs<'a>(
        f: &'a Fixture,
        revocations: &'a [DelegationRevocationV1],
    ) -> DelegationGrantRefs<'a> {
        DelegationGrantRefs {
            capability_class: &f.class,
            lease: &f.lease,
            bundle: &f.bundle,
            chain: &f.chain,
            revocations,
        }
    }

    #[test]
    fn delegated_effect_within_canonical_grant_is_allowed() {
        let f = fixture();
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap();
        assert!(report.within_grant());
        assert_eq!(report.reason_codes, vec!["within-canonical-grant"]);
        assert_eq!(report.canonical_owner, "authority-delegation");
        assert!(!report.local_truth_store);
    }

    #[test]
    fn effect_not_delegated_by_bundle_is_refused() {
        let f = fixture();
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.read")
            .unwrap();
        assert!(!report.within_grant());
        assert_eq!(
            report.reason_codes,
            vec!["effect-family-not-delegated-by-bundle"]
        );
    }

    #[test]
    fn dropped_ceiling_and_foreign_principal_are_refused() {
        let mut f = fixture();
        f.bundle.reduced_ceilings.clear();
        f.chain.delegated_principals = vec!["principal:other".into()];
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap();
        assert!(!report.within_grant());
        assert!(report
            .reason_codes
            .contains(&"bundle-exceeds-lease".to_string()));
        assert!(report
            .reason_codes
            .contains(&"lease-grantee-not-in-chain".to_string()));
    }

    #[test]
    fn revoked_lease_is_refused() {
        let f = fixture();
        let revocation = DelegationRevocationV1::new(
            "revocation:1",
            "lease:alice-to-agent",
            "principal:alice",
            "rotation",
            "2026-12-17T12:00:00Z",
            "chain:alice-agent",
        )
        .unwrap();
        let revocations = [revocation];
        let report = CanonicalDelegationGate
            .check(refs(&f, &revocations), "repo.write")
            .unwrap();
        assert!(!report.within_grant());
        assert!(report
            .reason_codes
            .contains(&"delegation-revoked".to_string()));
    }

    #[test]
    fn expired_chain_and_excess_depth_are_refused_with_reasons() {
        let mut f = fixture();
        f.chain.current_validity_state = AuthorityChainValidityStateV1::Expired;
        f.chain
            .delegated_principals
            .push("principal:sub-agent".into());
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap();
        assert!(!report.within_grant());
        assert!(report
            .reason_codes
            .contains(&"authority-chain-expired".to_string()));
        assert!(report
            .reason_codes
            .contains(&"delegation-depth-exceeds-capability-class".to_string()));
    }

    #[test]
    fn mismatched_links_are_refused() {
        let mut f = fixture();
        f.bundle.authority_lease_id = "lease:someone-else".into();
        f.lease.capability_class_id = "capability-class:other".into();
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap();
        assert!(report
            .reason_codes
            .contains(&"bundle-lease-mismatch".to_string()));
        assert!(report
            .reason_codes
            .contains(&"lease-capability-class-mismatch".to_string()));
    }

    #[test]
    fn malformed_canonical_artifact_is_an_error_not_a_refusal() {
        let mut f = fixture();
        f.chain.approval_refs.clear();
        let err = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap_err();
        assert!(matches!(
            err,
            DelegationError::CanonicalValidation {
                artifact: "AuthorityChainV1",
                ..
            }
        ));
        assert_eq!(
            CanonicalDelegationGate.check(refs(&fixture(), &[]), "  "),
            Err(DelegationError::EmptyEffectFamily)
        );
    }

    #[test]
    fn report_serializes_with_kebab_case_outcome() {
        let f = fixture();
        let report = CanonicalDelegationGate
            .check(refs(&f, &[]), "repo.write")
            .unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["outcome"], "within-grant");
        assert_eq!(json["schema"], DELEGATION_CHECK_REPORT_V1_SCHEMA);
    }
}
