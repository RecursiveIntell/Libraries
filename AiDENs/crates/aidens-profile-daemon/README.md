# aidens-profile-daemon

Version 0.2.0 starter plan for the AiDENs `autonomous-daemon` profile. This crate defines a plan; it does **not** start an unattended worker. The default enabled tool bundles are read-only (`repo-read`, `repo-list`, `file-stat`, and `repo-search`), while write, shell, network, scheduling, and dangerous auto-approval bundles are disabled. Memory is disabled and receipts are full. Risky operations require explicit permits.

This profile is a starter-local surface, not a supervised unattended daemon implementation.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Release notes

### 0.2.0

- Package the daemon starter profile plan at 0.2.0 with publication metadata and this README.
- This release documents the starter-plan scope and does not change the profile's public source behavior.

## License

MIT OR Apache-2.0. See the repository license files.
