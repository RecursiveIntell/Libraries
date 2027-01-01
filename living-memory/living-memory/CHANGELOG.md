# Changelog

## [Unreleased]
### Security
- Patch paths are checked in their plain spelling and without regard to case, so `./tests/a.rs` and
  `Tests/a.rs` are covered by `tests/**`. A patch path that is not written plainly is refused with
  the spelling to use.
