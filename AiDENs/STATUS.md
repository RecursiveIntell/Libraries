# AiDENs — P32 Schema Compatibility

**Run**: P32 | **Role**: schema-compatibility | **Status**: candidate | **Label**: p32-schema-compat-candidate

P32 remains a schema-compatibility candidate. Current certification is withheld.
**Last certified run**: P30. See `docs/codex-runs/CURRENT_RUN.json`.

The historical final verifier log records a failed gate; extracted replay is blocked.

## Crate inventory and legacy capability IDs

The four scaffold-only profile IDs below are retained for doctor reports.
Their status types now live under `aidens::profiles` and have no separate
workspace packages.

| Crate | Status |
|---|---|
| `aidens` | implemented |
| `aidens-agency-kit` | implemented |
| `aidens-app-kit` | implemented |
| `aidens-arbiter-kit` | implemented |
| `aidens-boundary-kit` | implemented |
| `aidens-budget-kit` | implemented |
| `aidens-capability-kit` | implemented |
| `aidens-cli` | implemented |
| `aidens-config` | implemented |
| `aidens-contracts` | implemented |
| `aidens-daemon-kit` | implemented |
| `aidens-delegation-kit` | implemented |
| `aidens-governance-kit` | implemented |
| `aidens-integration-tests` | implemented |
| `aidens-kernel-kit` | implemented |
| `aidens-memory-kit` | implemented |
| `aidens-permit-kit` | implemented |
| `aidens-plan-kit` | implemented |
| `aidens-profile-coding` | implemented |
| `aidens-profile-daemon` | scaffold-only |
| `aidens-profile-desktop` | scaffold-only |
| `aidens-profile-memory` | scaffold-only |
| `aidens-profile-research` | scaffold-only |
| `aidens-provider-kit` | implemented |
| `aidens-queue-kit` | implemented |
| `aidens-receipts` | implemented |
| `aidens-repair-kit` | implemented |
| `aidens-runner` | implemented |
| `aidens-schedule-kit` | implemented |
| `aidens-security-kit` | implemented |
| `aidens-testkit` | implemented |
| `aidens-tool-kit` | implemented |
| `aidens-wake-kit` | implemented |
| `boundary-compiler-core` | partial |

## Evidence boundary

Historical records are retained for diagnosis. They do not support a current
release or an installed-runtime claim.
