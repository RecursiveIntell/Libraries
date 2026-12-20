//! Canonical boundary compiler adapter.
//!
//! Bridges the standalone `boundary-compiler-core` microkernel into the
//! `aidens-contracts` / `aidens-boundary-kit` world. Every digest and receipt
//! type is converted at this boundary so downstream code sees only canonical
//! `aidens-contracts` types.

use aidens_contracts::{
    unset_record_id, ArtifactId, ArtifactKindV1, BoundaryCompileOutcomeV1,
    BoundaryCompileRequestV1, CanonicalBackpointerV1, DisplayDigestV1, DuplicateKeyFindingV1,
    JsonBoundaryRepairDisplayReportV1, RecordIdMaterial,
};
use boundary_compiler_core as bcc;

/// Canonicalization label for digests the boundary compiler produces.
const BOUNDARY_COMPILER_CANONICALIZATION: &str = "boundary-compiler-stable-sorted-json";

/// Convert a bcc `ContentDigest` (the stack's BLAKE3 content digest) into the
/// display-only `DisplayDigestV1` used by `aidens-contracts` receipts.
fn digest_to_display(opt: Option<bcc::ContentDigest>) -> Option<DisplayDigestV1> {
    opt.map(to_display_digest)
}

fn to_display_digest(digest: bcc::ContentDigest) -> DisplayDigestV1 {
    DisplayDigestV1::from_stack_content_digest_for_display(
        digest,
        BOUNDARY_COMPILER_CANONICALIZATION,
    )
}

/// Build a bcc profile from a canonical request.
fn request_to_profile(request: &BoundaryCompileRequestV1) -> bcc::BoundaryCompilerProfileV1 {
    let mut profile = bcc::BoundaryCompilerProfileV1::strict_json_default();
    if request.schema.is_some() {
        profile.schema_id = Some(request.schema_dialect.clone());
    }
    profile.treatment_critical_paths = request.treatment_critical_fields.clone();
    profile
}

/// Map a bcc `BoundaryCompileResultV1` into the canonical
/// `BoundaryCompileOutcomeV1`.
fn result_to_outcome(
    request_id: ArtifactId,
    result: bcc::BoundaryCompileResultV1,
) -> BoundaryCompileOutcomeV1 {
    let accepted = matches!(
        result.decision,
        bcc::BoundaryDecisionV1::Accept | bcc::BoundaryDecisionV1::RepairedAccept
    );
    let degraded = !matches!(result.decision, bcc::BoundaryDecisionV1::Accept);

    let mut reason_codes = Vec::new();
    if degraded {
        reason_codes.push(format!("{:?}", result.decision));
    }
    for err in &result.errors {
        reason_codes.push(format!("{:?}:{}", err.kind, err.message));
    }

    let display_digest = digest_to_display(result.canonical_digest.clone());

    let duplicate_key_findings: Vec<DuplicateKeyFindingV1> = result
        .parse_receipt
        .errors
        .iter()
        .filter(|e| matches!(e.kind, bcc::BoundaryErrorKind::DuplicateKey))
        .enumerate()
        .map(|(index, e)| {
            DuplicateKeyFindingV1::new(
                e.path.clone().unwrap_or_default(),
                e.message.clone(),
                None,
                None,
            )
            .with_occurrence_index(index)
        })
        .collect();

    let repair_receipt = result
        .repair_receipt
        .map(|rr| JsonBoundaryRepairDisplayReportV1 {
            receipt_id: unset_record_id(),
            kind: ArtifactKindV1::BoundaryRepair,
            changed: true,
            repair_kind: rr.repair_operator,
            degraded: true,
            before_raw_digest: Some(rr.before_digest.hex().to_string()),
            after_raw_digest: Some(rr.after_digest.hex().to_string()),
            before_display_digest: Some(to_display_digest(rr.before_digest)),
            after_display_digest: Some(to_display_digest(rr.after_digest)),
            treatment_critical_fields: rr.changed_paths.clone(),
            treatment_integrity_warnings: Vec::new(),
            hard_failed: false,
            warnings: Vec::new(),
            reason_codes: vec!["boundary-repair".into()],
            canonical_repair_record_ids: Vec::new(),
            canonical_backpointers: vec![CanonicalBackpointerV1::owner_type(
                "verification-control",
                "BoundaryRepairRecord",
                "canonical-boundary-repair-owner",
            )],
        })
        .map(|mut receipt| {
            receipt.receipt_id = receipt.content_receipt_id();
            receipt
        });

    let outcome_id = RecordIdMaterial::new("boundary-compile-outcome")
        .part("canonical-compile")
        .part(request_id.as_str())
        .debug(&accepted)
        .debug(&degraded)
        .opt(display_digest.as_ref().map(|digest| digest.digest.as_str()))
        .ids(
            duplicate_key_findings
                .iter()
                .map(|finding| &finding.finding_id),
        )
        .opt(
            repair_receipt
                .as_ref()
                .map(|receipt| receipt.receipt_id.as_str()),
        )
        .parts(&reason_codes)
        .id();

    BoundaryCompileOutcomeV1 {
        outcome_id,
        request_id,
        accepted,
        degraded,
        value: result.value,
        display_digest,
        duplicate_key_findings,
        schema_validation: None,
        repair_receipt,
        reason_codes,
        compiled_at: chrono::Utc::now(),
    }
}

/// Delegating boundary compile: strict parse path via the canonical bcc.
///
/// If bcc accepts, the result is a canonical `BoundaryCompileOutcomeV1`.
/// If bcc rejects (malformed JSON, duplicate keys, resource ceiling),
/// the caller should fall back to `aidens-boundary-kit`'s repair path
/// (`compile_with_repair`).
pub fn canonical_compile_json_boundary(
    request: BoundaryCompileRequestV1,
) -> BoundaryCompileOutcomeV1 {
    let profile = request_to_profile(&request);
    let raw = request.input.as_bytes();

    let bcc_result = bcc::compile_json_boundary(
        &profile,
        raw,
        request.schema.as_ref(),
        &profile.treatment_critical_paths,
    );

    result_to_outcome(request.request_id, bcc_result)
}
