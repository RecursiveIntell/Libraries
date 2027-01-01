# aidens-profile-desktop

Version 0.2.0 starter plan for the AiDENs `desktop-assistant` profile. The profile permits local read/search and proposing patches but never applies them automatically. Memory is optional, receipts are standard, and write, shell, network, and dangerous auto-approval bundles are disabled; risky operations require explicit permits.

This crate defines a plan, not an executable runner profile. The `aidens-desktop` app supports inspecting runs and deciding approvals, but the agent runner does not yet accept this profile.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Release notes

### 0.2.0

- Package the desktop starter profile plan at 0.2.0 with publication metadata and this README.
- This release documents the starter-plan scope and does not change the profile's public source behavior.

## License

MIT OR Apache-2.0. See the repository license files.
