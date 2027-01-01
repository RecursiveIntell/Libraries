# aidens-profile-memory

Version 0.2.0 starter plan for the AiDENs `memory-agent` profile. It requests required memory mode while enabling only read-only local tool bundles. Automatic memory writes, patch application, checks, shell, network, file writes, and dangerous auto-approval remain disabled; writes require an explicit permit and the canonical memory store.

This crate describes a profile plan only. The generic app runner does not inject persistent memory; canonical memory remains owned by `semantic-memory`. This profile is not itself a memory store or memory integration.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Release notes

### 0.2.0

- Package the memory-agent starter profile plan at 0.2.0 with publication metadata and this README.
- This release documents the starter-plan scope and does not change the profile's public source behavior.

## License

MIT OR Apache-2.0. See the repository license files.
