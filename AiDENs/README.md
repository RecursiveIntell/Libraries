# AiDENs

An orchestration, inspection, packaging, and supported-local runtime layer for the RecursiveIntell stack.

AiDENs wires providers, tools, receipts, profiles, and execution flows together. Canonical memory, governance, kernel, identity, and tool-contract semantics remain with their owner crates.

## Profiles

Each profile expands to a visible plan: which tools are on, which stay off,
the memory mode, the receipt level and the risks that need a permit. No
profile grants a risky capability by default. These are plan defaults;
application config can select different bundles.

| Profile | Package | Tier | What it is for |
|---|---|---|---|
| `chat-only` | `aidens-app-kit` | supported | chat with no tools |
| `coding-agent` | `aidens-profile-coding` | supported | read, propose and apply patches, run checks; side effects need permits |
| `memory-agent` | `aidens-profile-memory` | starter-local | memory plan and store configuration; generic runs do not inject remembered evidence |
| `autonomous-daemon` | `aidens-profile-daemon` | starter-local | read-only defaults and separate queue controls; no unattended worker |
| `research-workbench` | `aidens-profile-research` | starter-local | read-only local sources with full receipts for citations; no built-in web search yet |
| `desktop-assistant` | `aidens-profile-desktop` | starter-local | interactive local assistant that reads and proposes changes; the agent runner does not accept it yet |

Use `aidens-cli profile list` and `aidens-cli profile explain <id>` to see the
same table from the code. From Rust, the plans are in `aidens::prelude` (for
example `memory_agent_plan`) and the packages are under `aidens::profiles`.
The standalone profile packages are version 0.2.0; the published 0.1.0
versions were disabled scaffolds.

## Desktop app

`aidens-desktop` is a local app for operating a workspace: runs with their
receipts and digest checks, pending approval requests with approve and deny
(decided through the permit contracts and recorded in a hash-chained decision
log), the daemon queue and recurring schedules, the starter profiles, and
starting a run with approved permits attached. It is a small Rust server that
renders plain HTML with no scripts; open it in a browser or an app-mode window.

```bash
cd AiDENs
cargo run -p aidens-desktop -- --workspace ~/aidens-workspace
# then open the printed http://127.0.0.1:7878/?token=... address
```

Why it is built this way, the workspace layout, the approval flow and its
limits are in [docs/desktop-app.md](docs/desktop-app.md).

## Recorded support status

The checked-in [run record](docs/codex-runs/CURRENT_RUN.json) identifies `P32`, with certification status `candidate`, support label `p32-schema-compat-candidate`, and last certified run `P30`. It records schema compatibility as enabled and boundary-compiler work as no longer deferred.

The current certification flags are false. The historical record contains a
failed final verifier log and blocked extracted replay. A current workspace
CI result is useful but does not qualify an extracted package or deployment.

## Getting started

From the Libraries repository root:

```bash
cd AiDENs
cargo metadata --no-deps --format-version 1
cargo test --workspace --locked --all-targets
```

For the broader verification workflow, first read [AGENTS.md](AGENTS.md), the [support profile](SUPPORT_PROFILE.md), and the scripts it invokes, then run:

```bash
bash scripts/verify_current.sh .
```

The verifier writes logs under `target/verify-current` by default and checks documentation/run consistency before Rust gates. The current source basis and limitations are linked from the ledger.

## Workspace guide

- [Cargo.toml](Cargo.toml): current workspace members and dependencies
- [crates/](crates/): contract, provider, tool, security, receipt, runner, CLI, profile, and integration-test packages
- [examples/](examples/): local coding, memory-grounded, and daemon-oriented examples
- [scripts/](scripts/README.md): verification and packaging entry points
- [tests/](tests/README.md) and [schemas/](schemas/README.md): test and contract guidance
- [docs/codex-runs/](docs/codex-runs/): recorded run state and historical artifacts
- [CANONICAL_OWNER_MAP.md](CANONICAL_OWNER_MAP.md): ownership boundaries

Choose an example's instructions and required capabilities before running it. A fixture or packaging check does not establish broad autonomous execution, provider compatibility, or deployment readiness.
