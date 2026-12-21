# Changelog

## [0.1.2] - 2026-12-21
### Added
- Restores the 0.1.1 authority/effects hardening surface into the Libraries
  source tree: `CompensatingAction`, `ControlData`/`UntrustedData`,
  `EffectIntent`/`EffectScope`/`EffectTargetSpec`, `ToolReceiptPhase`
  (preflight/outcome) and `ToolReceiptResolution`, `AuthorityLineageEntry`
  and `verify_authority_lineage`, and `ToolReceiptPersistence::is_durable`.
- Brings the 0.1.1 hardening tests (`authority_effects_hardening`,
  `loom_permit_test`) into the workspace tree.

### Changed
- Test expectations for typed IDs use the current `stack-ids` behaviour
  (no namespace prefix added by `::new`).

### Kept
- The `tool_observation_store` module and its semantic-memory-backed tests.

## [0.1.1] - 2026-07-15
### Added
- Authority/effects hardening (published from a branch not merged to main until now).
