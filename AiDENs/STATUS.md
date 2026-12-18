# AiDENs — P32 Schema Compatibility

**Run**: P32 | **Role**: schema-compatibility | **Status**: candidate | **Label**: p32-schema-compat-candidate

P32 remains a schema-compatibility candidate. Current certification is withheld.
**Last certified run**: P30. See `docs/codex-runs/CURRENT_RUN.json`.

The historical final verifier log records a failed gate; extracted replay is blocked.

## Crate inventory and legacy capability IDs

The four starter profiles (daemon, desktop, memory, research) are workspace
packages again, each with a plan, a status and tests; none is scaffold-only.
The memory plan does not inject persistent memory into generic runs. The daemon
plan does not supervise or execute queued work. Both remain starter-local.

The research plan is the only plan with network tools: `aidens-tool-kit` now
ships Keenable-backed `aidens:web-search:1` and `aidens:web-fetch:1`
(`analysis` risk class, permit scoped to `https://api.keenable.ai`), tested
against a mock transport only. No live Keenable call is part of the gates.
Keenable is the default provider behind the `WebSearchProvider` trait;
`tools.web_provider` or `AIDENS_WEB_PROVIDER` selects another built-in
provider (only `keenable` exists today), and the permit scope follows the
selected provider. A test plugs a fake second provider into both tools.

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
| `aidens-desktop` | partial |
| `aidens-governance-kit` | implemented |
| `aidens-integration-tests` | implemented |
| `aidens-kernel-kit` | implemented |
| `aidens-memory-kit` | implemented |
| `aidens-permit-kit` | implemented |
| `aidens-plan-kit` | implemented |
| `aidens-profile-coding` | implemented |
| `aidens-profile-daemon` | implemented |
| `aidens-profile-desktop` | implemented |
| `aidens-profile-memory` | implemented |
| `aidens-profile-research` | implemented |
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

## Desktop app

`aidens-desktop` (partial, starter-local) serves a local operator app: runs and
receipts, approve or deny pending approval requests through the permit
contracts, a read-only view of the daemon queue and schedules, profiles, and
starting agent runs with the local mock provider route. Run it with
`cargo run -p aidens-desktop -- --workspace <dir>`; see `docs/desktop-app.md`.
It does not supervise the daemon, run unattended work, or let agents run under
the `desktop-assistant` profile.

## Evidence boundary

Historical records are retained for diagnosis. They do not support a current
release or an installed-runtime claim.
