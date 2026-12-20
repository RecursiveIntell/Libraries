use agent_evidence_workbench::{
    adjudicator::adjudicate,
    evidence::{
        bundle_for_claim, bundle_for_claim_with_bindings, verify_evidence_binding, BindingError,
        SourceVersionIdentity,
    },
    model::{AgentClaim, ClaimStatus, EvidenceItem, EvidenceKind},
};
use claim_ledger::SupportState;
use sha2::{Digest, Sha256};

fn manifest_item(id: &str) -> EvidenceItem {
    EvidenceItem {
        id: id.into(),
        kind: EvidenceKind::Transcript,
        source: "trusted-source-v1".into(),
        digest: "not-a-verified-binding".into(),
        summary: "manifest-only metadata".into(),
        exit_code: Some(0),
        duration_ms: 1,
    }
}

fn verified_claim() -> AgentClaim {
    AgentClaim {
        id: "claim-1".into(),
        text: "A verified workbench assertion".into(),
        normalized_predicate: "verified assertion".into(),
        source_quote: "quoted text".into(),
        source_location: Some("span-1".into()),
        status: ClaimStatus::Verified,
    }
}

#[test]
fn unbound_manifest_items_are_omitted_from_citations() {
    let item = manifest_item("manifest-item-1");
    let bundle = bundle_for_claim(&verified_claim(), std::slice::from_ref(&item));

    assert!(bundle.evidence_links.is_empty());
    assert_eq!(bundle.omitted_evidence_refs, vec!["manifest-item-1"]);
}

fn source_item(id: &str, source: &str, bytes: &[u8]) -> EvidenceItem {
    EvidenceItem {
        id: id.into(),
        kind: EvidenceKind::FileChange,
        source: source.into(),
        digest: hex::encode(Sha256::digest(bytes)),
        summary: "caller-provided source bytes".into(),
        exit_code: None,
        duration_ms: 0,
    }
}

#[test]
fn rejects_wrong_trusted_source_and_wrong_digest() {
    let bytes = b"the exact cited phrase";
    let item = source_item("item", "source-A", bytes);
    let wrong_source = SourceVersionIdentity::new("source-B", "v1");
    assert_eq!(
        verify_evidence_binding(&item, &wrong_source, bytes, 4..15, "exact cited"),
        Err(BindingError::SourceMismatch)
    );

    let wrong_digest = SourceVersionIdentity::new("source-A", "v1");
    let other_bytes = b"different source bytes";
    assert_eq!(
        verify_evidence_binding(&item, &wrong_digest, other_bytes, 0..4, "diff"),
        Err(BindingError::DigestMismatch)
    );
}

#[test]
fn rejects_swapped_quote_and_non_utf8_range_boundary() {
    let bytes = "aéz".as_bytes();
    let item = source_item("item", "source", bytes);
    let source = SourceVersionIdentity::new("source", "immutable-v3");
    assert_eq!(
        verify_evidence_binding(&item, &source, bytes, 1..3, "wrong"),
        Err(BindingError::QuoteMismatch)
    );
    assert_eq!(
        verify_evidence_binding(&item, &source, bytes, 2..3, ""),
        Err(BindingError::InvalidUtf8Range)
    );
}

#[test]
fn admits_exact_quotes_from_distinct_trusted_source_versions_as_citations_only() {
    let bytes_a = b"prefix alpha suffix";
    let bytes_b = b"prefix beta suffix";
    let item_a = source_item("item-a", "source-a", bytes_a);
    let item_b = source_item("item-b", "source-b", bytes_b);
    let binding_a = verify_evidence_binding(
        &item_a,
        &SourceVersionIdentity::new("source-a", "immutable-a-7"),
        bytes_a,
        7..12,
        "alpha",
    )
    .unwrap();
    let binding_b = verify_evidence_binding(
        &item_b,
        &SourceVersionIdentity::new("source-b", "immutable-b-2"),
        bytes_b,
        7..11,
        "beta",
    )
    .unwrap();

    let bundle = bundle_for_claim_with_bindings(
        &verified_claim(),
        &[item_a, item_b],
        &[binding_a, binding_b],
    );
    assert_eq!(bundle.evidence_links.len(), 2);
    assert_eq!(bundle.evidence_links[0].source_id, "source-a");
    assert_eq!(bundle.evidence_links[0].quote, "alpha");
    assert_eq!(bundle.evidence_links[0].span_id, "immutable-a-7:7-12");
    assert_eq!(bundle.evidence_links[1].source_id, "source-b");
    assert_eq!(bundle.evidence_links[1].quote, "beta");
    assert_eq!(bundle.evidence_links[1].span_id, "immutable-b-2:7-11");
    assert!(bundle.omitted_evidence_refs.is_empty());
}

#[test]
fn verified_workbench_flag_without_independent_admission_is_not_strong_support() {
    let item = manifest_item("manifest-item-2");
    let adjudicated = adjudicate(&verified_claim(), &[item]);

    assert_eq!(adjudicated.judgment.support_state, SupportState::Unknown);
    assert!(!adjudicated.judgment.support_state.is_strong());
}

#[test]
fn assessment_labels_without_admission_are_not_ledger_verdicts() {
    for status in [
        ClaimStatus::Partial,
        ClaimStatus::Unsupported,
        ClaimStatus::Contradicted,
    ] {
        let mut claim = verified_claim();
        claim.status = status;
        let judgment = adjudicate(&claim, &[manifest_item("manifest-item-3")]).judgment;
        assert_eq!(
            judgment.support_state,
            SupportState::Unknown,
            "workbench label {:?} is not a ledger judgment",
            claim.status
        );
    }
}
