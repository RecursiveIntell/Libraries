# contract-schema-gen

Canonical JSON schema generator for the supported release lane.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; it is built against newer releases of the workspace crates.

## Usage

```rust
use contract_schema_gen::{generate_schemas, check_against_dir};
```

## Purpose

This crate is the schema source of truth for the canonical contract surfaces:

- `semantic-memory-forge::ExportEnvelopeV3`
- `forge-memory-bridge::ProjectionImportBatchV3`
- `constraint-compiler::CompileOutput`
- `kernel-execution::ExecutionReport`
- `kernel-oracles::OracleAssessment`

The generated artifacts are committed under `../schemas/`, and the supported
gate verifies them with:

```bash
# Run from the Libraries repository root.
cargo run -p contract-schema-gen -- schemas.generated
cargo run -p contract-schema-gen -- --check schemas
bash scripts/check_schema_compat.sh
```

## Ecosystem

**Depends on:**
- `semantic-memory-forge`, `forge-memory-bridge`, `constraint-compiler`, `kernel-execution`, `kernel-oracles`
- `semantic-memory`, `forge-pilot`, `knowledge-runtime`, `mechanism-runtime`
- `assurance-runtime`, `attestation-exchange`, `authority-delegation`, `constitutional-memory`, `continuity-runtime`
- `discovery-portfolio`, `effect-runtime`, `federated-settlement`
- `remote-oracle-admission`, `profile-runtime`, `spec-execution`
- `verification-adjudication`, `verification-calibration`, `verification-control`, `verification-policy`

**Depended on by:** (leaf crate -- no downstream consumers)

## stack-ids integration

This crate does not use `stack-ids` directly. It generates JSON schemas from
types defined in sibling crates, many of which embed stack-ids identity types
in their schema output.
