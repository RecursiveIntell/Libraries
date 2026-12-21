# Changelog

## [0.1.2] - 2026-12-21
### Added
- Restores the 0.1.1 evaluation harnesses into the Libraries source tree:
  `hyperquant_eval` (HyperQuant lattice fixture evaluation) and `rag`
  (retrieval-quality fixture metrics), with their integration tests.
- Adds the `hyperquant = "0.1.0"` dependency used by the HyperQuant harness.

### Changed
- Keeps the v2 `BenchmarkReceipt::receipt_hash` (binds all measured fields).

## [0.1.1] - 2026-06-26
### Added
- HyperQuant and RAG evidence harnesses (published from a branch not merged
  to main until now).
