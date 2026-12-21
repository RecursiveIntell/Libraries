# Changelog

## 0.3.0

### Breaking

- `LedgerEvent` remains exhaustive and gains `SourceSupportObservationV1` and `AdmissionEvent`. Callers with exhaustive matches must handle both variants.
- Snapshot v1 does not project either new event. Compaction must preserve the unprojected tail or reject the snapshot. A 0.2.1 reader rejects the new event tags.
- Upgrade readers before enabling writers that emit the new events. See `MIGRATION.md`.

### Added

- `SourceSupportObservationV1` records a source report without admitting support.
- `trust_root` loads an operator-provisioned public trust root from disk.
- `v2_admission` verifies native signed admissions, folds V2 snapshots, and builds admission signature preimages.
- `public_artifact_digest` hashes release-artifact bytes.
- `AdmissionEvent` carries a verified native admission on the hash chain.
- Contradiction candidates no longer change support projections until resolved; legacy candidate-only snapshot poisoning is repaired without rewriting history.

## 0.2.1

- Published patch on the 0.2 ledger integrity API.

## 0.2.0

- Stable IDs use the `claim-ledger.stable-id.v2` preimage.
- Ledger builders, digests, and JSONL parsing return `Result`.
- `verify_ledger` requires `ExpectedLedgerHead`.
- Proof-debt waivers require explicit verified authorization and no longer directly credit a budget.
