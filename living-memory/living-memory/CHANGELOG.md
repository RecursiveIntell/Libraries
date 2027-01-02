# Changelog

## [Unreleased]
### Security
- Patch paths are checked in their plain spelling and without regard to case, so `./tests/a.rs` and
  `Tests/a.rs` are covered by `tests/**`. A patch path that is not written plainly is refused with
  the spelling to use.
- Checks on the host inherit environment variables by exact name, apart from a few families that hold
  only build settings, and never one whose name looks like a credential. `CARGO_REGISTRY_TOKEN` used
  to get through. So did `CARGO_HTTP_PROXY` and remote cache addresses, which can hold a password:
  pass those to the command yourself if a check needs them.
