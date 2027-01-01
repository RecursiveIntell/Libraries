# Changelog

## [Unreleased]

### Security
- Governance gate: a claim that the authority delegation is invalid always blocks the loop. It used
  to count only when there was an effect preflight too. The preflight's content is now read: only
  `commit_eligible` lets the loop act, `advisory_only` lets it observe, and anything else blocks it.
- With advisory-only governance the loop executes, exports and imports nothing.
- When there are several claims about one thing, the newest decides. It used to be the oldest.

### Added
- `.kind()` method on error types for stable programmatic matching (PRIMITIVES_CONTRACT S2)
