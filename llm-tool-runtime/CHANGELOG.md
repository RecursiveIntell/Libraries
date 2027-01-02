# Changelog

## [Unreleased]
### Security
- The end of an approval grant is compared as a time, not as text. A grant whose end was written with
  a UTC offset could stay valid for hours too long, or end too early. An end that is not an RFC 3339
  time now counts as expired.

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
