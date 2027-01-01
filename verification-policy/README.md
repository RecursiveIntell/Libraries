# verification-policy

Canonical verification policy, approval, and execution-permit artifacts.

> **Upgrading from 0.1.0:** 0.2.0 is a new release line. Treat it as not API-compatible with 0.1.0; some public types, or types re-used from other workspace crates, may have changed.

## Usage

```sh
cargo add verification-policy
```

```rust
use verification_policy::{
    PolicyDecision, ExecutionPermit, CommitToken, V25CitationContext,
};
```

## Ecosystem

**Depends on:**
- `stack-ids` -- identity primitives (policy, approval, and profile IDs)
- `llm-tool-runtime` -- tool receipt types
- `verification-control` -- check plans, promotion class, and case types

**Depended on by:**
- `verification-adjudication`
- `profile-runtime`
- `contract-schema-gen`
- `forge-pilot`
- `kernel-conformance`

## stack-ids integration

Policy and profile IDs (`PolicyDecisionId`, `ApprovalRecordId`,
`EffectPolicyProfileId`, `DelegationPolicyProfileId`, etc.) are all sourced
from `stack-ids`. The `V25CitationContext` type is re-exported from
`verification-control`.
