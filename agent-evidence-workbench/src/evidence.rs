use crate::model::{AgentClaim, EvidenceItem};
use claim_ledger::{EvidenceBundle, EvidenceLink, EvidenceRelation};
use sha2::{Digest, Sha256};
use std::ops::Range;
use thiserror::Error;

/// Caller-supplied, trusted immutable identity for one source version.
/// This identity is separate from `EvidenceItem::source`; neither its path nor
/// any other untrusted manifest field is opened or used to obtain source bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceVersionIdentity {
    source_id: String,
    version_id: String,
}

impl SourceVersionIdentity {
    /// Construct a trusted identity supplied by the caller independently of the
    /// evidence manifest. `version_id` must identify an immutable source version.
    pub fn new(source_id: impl Into<String>, version_id: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            version_id: version_id.into(),
        }
    }

    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    pub fn version_id(&self) -> &str {
        &self.version_id
    }
}

/// A validated quote binding. Private fields prevent callers from constructing
/// citation-eligible evidence without `verify_evidence_binding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEvidenceBinding {
    evidence_item_id: String,
    source: SourceVersionIdentity,
    source_digest: String,
    byte_range: Range<usize>,
    exact_quote: String,
}

impl VerifiedEvidenceBinding {
    pub fn evidence_item_id(&self) -> &str {
        &self.evidence_item_id
    }

    pub fn source(&self) -> &SourceVersionIdentity {
        &self.source
    }

    pub fn source_digest(&self) -> &str {
        &self.source_digest
    }

    pub fn byte_range(&self) -> Range<usize> {
        self.byte_range.clone()
    }

    pub fn exact_quote(&self) -> &str {
        &self.exact_quote
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BindingError {
    #[error("evidence item source does not match trusted source identity")]
    SourceMismatch,
    #[error("source bytes SHA-256 does not match the evidence item digest")]
    DigestMismatch,
    #[error("quote byte range is outside source bytes")]
    RangeOutOfBounds,
    #[error("quote range is not a UTF-8 character boundary or source text is invalid UTF-8")]
    InvalidUtf8Range,
    #[error("quote does not exactly match the selected source byte range")]
    QuoteMismatch,
}

/// Verify a citation against caller-provided bytes and a separately supplied
/// trusted immutable source identity. This performs no path access and does not
/// admit support: it only proves that the item digest identifies these bytes
/// and that `exact_quote` is exactly the UTF-8 text at `byte_range`.
pub fn verify_evidence_binding(
    item: &EvidenceItem,
    source: &SourceVersionIdentity,
    source_bytes: &[u8],
    byte_range: Range<usize>,
    exact_quote: &str,
) -> Result<VerifiedEvidenceBinding, BindingError> {
    if item.source != source.source_id {
        return Err(BindingError::SourceMismatch);
    }
    let digest = hex::encode(Sha256::digest(source_bytes));
    if item.digest != digest {
        return Err(BindingError::DigestMismatch);
    }
    if byte_range.start > byte_range.end || byte_range.end > source_bytes.len() {
        return Err(BindingError::RangeOutOfBounds);
    }
    let selected = std::str::from_utf8(&source_bytes[byte_range.clone()])
        .map_err(|_| BindingError::InvalidUtf8Range)?;
    if selected != exact_quote {
        return Err(BindingError::QuoteMismatch);
    }
    Ok(VerifiedEvidenceBinding {
        evidence_item_id: item.id.clone(),
        source: source.clone(),
        source_digest: digest,
        byte_range,
        exact_quote: exact_quote.to_owned(),
    })
}

/// Build a bundle using only citation bindings created by
/// `verify_evidence_binding`; every considered but unbound manifest item is
/// retained in `omitted_evidence_refs` rather than promoted to a citation.
pub fn bundle_for_claim_with_bindings(
    claim: &AgentClaim,
    items: &[EvidenceItem],
    bindings: &[VerifiedEvidenceBinding],
) -> EvidenceBundle {
    let mut bundle = EvidenceBundle::new(&claim.id);
    for item in items {
        let binding = bindings.iter().find(|binding| {
            binding.evidence_item_id == item.id
                && binding.source.source_id == item.source
                && binding.source_digest == item.digest
        });
        if let Some(binding) = binding {
            bundle.evidence_links.push(EvidenceLink {
                relation: EvidenceRelation::Mentions,
                source_id: binding.source.source_id.clone(),
                span_id: format!(
                    "{}:{}-{}",
                    binding.source.version_id, binding.byte_range.start, binding.byte_range.end
                ),
                quote: binding.exact_quote.clone(),
                digest: binding.source_digest.clone(),
                support_role: format!("{:?}", item.kind),
            });
        } else {
            bundle.omitted_evidence_refs.push(item.id.clone());
        }
    }
    bundle
}

/// Manifest metadata alone is unbound and therefore omitted from citations.
pub fn bundle_for_claim(claim: &AgentClaim, items: &[EvidenceItem]) -> EvidenceBundle {
    bundle_for_claim_with_bindings(claim, items, &[])
}

pub fn bundles_for_claims(claims: &[AgentClaim], items: &[EvidenceItem]) -> Vec<EvidenceBundle> {
    claims
        .iter()
        .map(|claim| bundle_for_claim(claim, items))
        .collect()
}
