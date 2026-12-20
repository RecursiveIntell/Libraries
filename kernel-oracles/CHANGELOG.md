# Changelog

## [Unreleased]

- **Breaking API/schema update:** oracle support and satisfied-constraint results
  are `Option` values (`None` means not evaluated; it does not mean false or
  zero). Downstream inference output uses V2 schemas; the checked-in V1 schemas
  remain unchanged. Rust consumers must handle `None`, and wire consumers should
  validate against `inference-advisory-v2` / `inference-explanation-v2` when
  consuming the new shape.
