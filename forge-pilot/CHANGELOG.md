# Changelog

## [Unreleased]

### Security
- Governance gate: a claim that the authority delegation is invalid always blocks the loop. It used
  to count only when there was an effect preflight too. The preflight's content is now read: only
  `commit_eligible` lets the loop act, `advisory_only` lets it observe, and anything else blocks it.
- With advisory-only governance the loop executes, exports and imports nothing.
- When there are several claims about one thing, the newest decides. It used to be the oldest.
- Terminal app: a provider key typed in the setup is kept for the session only, and the setup shows
  at most its last four characters. Put the key in `FORGE_PILOT_API_KEY` to have it every time. A key
  that an earlier version saved keeps working until you type a new one. The settings file is now
  readable by its owner only.

### Added
- `.kind()` method on error types for stable programmatic matching (PRIMITIVES_CONTRACT S2)
