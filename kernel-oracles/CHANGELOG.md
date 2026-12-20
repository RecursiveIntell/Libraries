# Changelog

## [Unreleased]

- Make oracle support and satisfied-constraint counts explicitly unevaluated
  (`Option::None`) until their evaluators exist; downstream inference risk gates
  continue to block unless support is explicitly evaluated as `Some(true)`.
- Regenerate the checked-in oracle and inference schemas for nullable evaluation
  results.
