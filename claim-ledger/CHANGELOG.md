# Changelog

## 0.3.0

### Breaking

- `LedgerEvent` is still exhaustive and now includes `SourceSupportObservationV1` and `AdmissionEvent`. Callers that match on every variant must handle both.
- Snapshot v1 does not project either new event. Compaction must preserve the tail or reject the snapshot. A 0.2.1 reader rejects the new tags.
- Upgrade readers before writers that emit the new events. See `MIGRATION.md`.

### Added

- `SourceSupportObservationV1` records a source report. It does not admit support.
- `trust_root` loads an operator-provisioned public trust root from disk.
- `v2_admission` verifies a native signed admission (`verify_admission`), folds a V2 snapshot, and builds the admission signature preimage.
- `public_artifact_digest` for release-artifact bytes.
- `AdmissionEvent` carries that signed admission on the hash chain.

## 0.2.1

- Published patch on the 0.2 ledger integrity API.

## 0.2.0

- Stable IDs use the `claim-ledger.stable-id.v2` preimage.
- Ledger builders, digests, and JSONL parsing return `Result`.
- `verify_ledger` requires `ExpectedLedgerHead`.
- Proof-debt waivers no longer credit a budget. Authorization is split into `ProofDebtWaiverReceipt` and `VerifiedProofDebtWaiver`.
