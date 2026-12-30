# kernel-oracles

Bounded exact, conservative, temporal replay, and refutation paths for the recursive inference kernel.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Usage

```rust
use kernel_oracles::{OracleAssessment, OracleMode, OracleParityCertificate};
```

## Scope

This crate selects bounded oracle slices, compares local delta and baseline
execution outputs, replays temporal snapshots, and searches for bounded
structural hyperedge-membership perturbation witnesses over compiled kernel
artifacts. These are local diagnostics: they do not evaluate constraint
satisfaction, establish semantic/real-world support, or prove general oracle
correctness. `supported` is `None` until an actual support evaluator runs;
`eligible_for_bounded_assessment` records slice-only eligibility. The constraint
count is also `None` until a constraint evaluator actually evaluates
satisfaction, so unevaluated is not confused with a measured zero.

## Non-goals

- no string-time ordering shortcuts
- no unbounded search
- no authority over truth or promotion

## Ecosystem

**Depends on:**
- `stack-ids` -- identity primitives (`ContentDigest`, `OracleSliceId`, `RegionId`)
- `constraint-compiler` -- compiled graph artifacts
- `forge-memory-bridge` -- projection import batch types
- `kernel-execution` -- execution baselines for oracle evaluation
- `recursive-kernel-core` -- kernel operator metadata

**Depended on by:**
- `kernel-conformance`
- `knowledge-runtime`
- `forge-pilot`
- `contract-schema-gen`

## stack-ids integration

Uses `ContentDigest`, `OracleSliceId`, and `RegionId` from `stack-ids` for
oracle slice identification and content addressing.
