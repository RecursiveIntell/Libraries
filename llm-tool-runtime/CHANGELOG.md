# Changelog

## 0.2.0

### Breaking

Removed the 0.1.1 authority-lineage and effect-intent surface. These items are no longer public:

- `ToolReceiptPhase`, `ToolReceiptResolution`
- `AuthorityLineageEntry`, `verify_authority_lineage`
- `ControlData`, `accept_control_data`, `UntrustedData`
- `EffectIntent`, `EffectScope`, `EffectTargetSpec`, `describe_effect`, `effect_digest`
- `CompensatingAction`
- `method_digest`, `nonce`, `expires_at`, `is_durable`, `consume`, `validate_binding`, and `digest` helpers that existed only for that surface

### Added

- `tool_observation_store`: a `ToolObservationMemory` implementation on `semantic_memory::MemoryStore`. Search hits are candidates and are re-read by fact id before they are returned.
- Required dependency on `semantic-memory` 0.7.0. `semantic-memory-forge` 0.1.1 and `stack-ids` 0.1.3 stay registry-compatible.
- Repository, homepage, documentation, keywords, and categories restored for the Libraries monorepo.

## 0.1.1

- Published release with forge receipt types and the authority-lineage helpers removed above.

## 0.1.0

- Initial tool contracts, registry, dispatch, and receipt plumbing.
