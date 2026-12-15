# Changelog

## 0.7.0

Compared with crates.io `0.5.15`. crates.io `0.6.0` was yanked and is not this lineage: its repository field pointed at `www.github.com/recursiveintell/semantic-memory`, and its public enums do not match `0.5.15` or this tree. `0.6.0` cannot be reused, and `0.6.1` would claim compatibility with that yanked crate, so this breaking release is `0.7.0`.

### Breaking

- `MemoryError` remains exhaustive and gains `DerivedFactConflict`, `AuthoritySnapshotChanged`, and `AuthorityHistoryRetained`.
- `ReplicaApplyOutcome` gains `StalePredecessor`.
- `boundary-compiler` dependency is `0.2.0` (the `0.1.1` root digest and admission types now live in `registry_v1`).

### Added

- Integrity snapshots and orphaned-authority quarantine planning: `IntegritySnapshotV1`, `create_integrity_snapshot`, `plan_orphaned_authority_quarantine`.
- Governed witnessed search v2: `search_governed_witnessed_v2` and `GovernedWitnessedSearchResponseV2`.
- Verified fact supersede: `FactSupersedePayloadV1`, `FactSupersedeReplicaEnvelopeV1`, `apply_verified_fact_supersede`, `insert_derived_fact_once`.
- Episode versions: `append_episode_version`, `episode_as_of`.
- `LlmReceiptMetadataV1` and whole-path receipt types.
- `open_existing_read_only_with_embedder` and SQLite connection diagnostics.
- Store implementation split across projection, search, graph-edge, and utility modules. `MemoryStore` remains the entry point.

### Changed

- `repository` was already the public Libraries monorepo. `homepage` now matches it. The `0.5.15` crates.io metadata pointed at the archived `RecursiveIntell/semantic-memory` repository.
- Deprecation removal conditions are documented on deprecated embedder items.

### Publish blocker

`poly-kv` is an optional path dependency at `0.2.0-alpha.1`, which is not on crates.io (`0.1.0-alpha.1` is yanked; the newest published pre-release is `0.1.0-alpha.3`). `cargo publish --dry-run` cannot succeed until `boundary-compiler` 0.2.0 and `poly-kv` 0.2.0-alpha.1 are published. `cargo package` is the local archive check.

## 0.5.15

- Last non-yanked crates.io release of this lineage (2026-08-17).
