# Changelog

## 0.1.1

### Fixed

- Use `ContentDigest::hex()` rather than accessing its private tuple field, restoring compatibility with `stack-ids` 0.1.3 after digest-field encapsulation.
- Declare the `stack-ids` 0.1.3 registry requirement alongside the workspace path so the crate can be packaged and published.

### Added

- `.kind()` method on error types for stable programmatic matching (PRIMITIVES_CONTRACT S2).
- P6 example fixtures.

## 0.1.0

- Initial typed attestation exchange contracts for envelope, trust-root, and transparency artifacts.
