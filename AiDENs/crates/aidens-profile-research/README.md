# aidens-profile-research

Version 0.2.0 starter plan for the AiDENs `research-workbench` profile. It enables read-only local tools plus permit-gated `web-search` and `web-fetch`, with optional memory and full receipts. Network calls send queries or URLs to the configured web provider. Keenable is the default provider, and each network call requires an explicit permit scoped to its endpoint. Other enabled provider endpoints must be scoped accordingly. Saving findings to memory also requires a permit.

Web results are leads, not verified citations. This crate defines a plan; it does not itself perform searches, verify sources, or write reports. Keenable is the only built-in search provider.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Release notes

### 0.2.0

- Package the research-workbench starter profile plan at 0.2.0 with publication metadata and this README.
- This release documents the starter-plan scope and does not change the profile's public source behavior.

## License

MIT OR Apache-2.0. See the repository license files.
