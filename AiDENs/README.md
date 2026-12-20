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
| `research-workbench` | `aidens-profile-research` | starter-local | read-only local sources plus Keenable web search and page fetch, with full receipts for citations; the only profile with network tools, and each web call needs a permit |
| `desktop-assistant` | `aidens-profile-desktop` | starter-local | interactive local assistant that reads and proposes changes; the agent runner does not accept it yet |

### Web search (research profile only)

The research profile turns on two network tools, `aidens:web-search:1` and
`aidens:web-fetch:1`, backed by [Keenable](https://keenable.ai). The query or
the URLs leave your machine and go to `https://api.keenable.ai`, so each call
needs a permit scoped to that endpoint (risk class `analysis`); without one the
tools are listed as blocked with an approval request. Every other profile keeps
network off, and a config may enable `web-search` or `web-fetch` only with
`profile_id = "research-workbench"` and `security.network_policy = "permit-gated"`.

No paid plan is needed. Without a key the tools use Keenable's keyless public
endpoints, free with an hourly cap per IP address. A free key raises that to
100,000 requests a month (then $4 per 1,000, prepaid): put it in the
`KEENABLE_API_KEY` environment variable, never in `aidens.toml`. The key goes
only into the `X-API-Key` request header; it is redacted from debug output and
never written to tool output or receipts. Web results are leads to read, not
verified citations. `aidens run --permit-json <grant>` loads scoped grants
(the same JSON as `agent run --permit-json`) and hands them to the runner's
dispatcher. Without a grant for the provider endpoint, web calls stop at the
approval request. This is covered by tests with a mock transport, not by a
live network check. A grant is reusable within its declared
scope until it expires or is revoked; it is not single-use. Grants from
`permit approve` expire after 15 minutes by default. `permit revoke` produces
an append-only revocation record; pass the record to `aidens run
--revocation-json` and a revoked grant is refused even inside its expiry.
Fetched page text is wrapped in an explicit untrusted-data marker. The marker
labels the text for the model; it is not a guarantee against prompt injection. `agent run` stays safe-coding only: it does not
register web tools, so its `--permit-json` applies to write and shell tools.

Keenable is the default provider, not a fixed part of the tools. Both tools
call a `WebSearchProvider` trait (`aidens-tool-kit/src/web_provider.rs`):
provider-neutral query and result types, plus `provider_id`, `permit_scope`,
`access_label`, `endpoint`, `search` and an optional `fetch`. Tool output
records the provider's id, endpoint and access label, and options only one
engine understands go in the tool's `provider_options` object (for Keenable:
`mode`, `objective`, `acquired_after` and the like), which the provider decodes
into its own typed options and rejects if unknown. To select a provider, set
`web_provider = "<id>"` under `[tools]` in `aidens.toml`, or the
`AIDENS_WEB_PROVIDER` environment variable; config wins over the environment,
the default is `keenable`, and an unknown id is rejected by config validation
and leaves the web tools declared but not executable (never a silent fallback).
To add an engine, implement `WebSearchProvider`, add its arm to
`web_provider_from_id` and its id to `WEB_PROVIDER_IDS` (and to
`aidens_config::WEB_PROVIDER_IDS`; a test keeps the two equal), or pass it
directly with `registry_from_enabled_bundles_with_web_provider`. The permit
scope is always the selected provider's origin, so a permit granted for
Keenable does not cover another provider: switching needs a new permit.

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
