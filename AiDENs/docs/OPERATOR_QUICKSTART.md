# Operator Quickstart

These commands exercise the P28 supported-local path. They use local/mock execution, emit receipts/run bundles, and do not require cloud credentials.

## Local Agent Run

```bash
cargo run -p aidens-cli -- agent validate --spec examples/agents/local-coding-agent/agent.json
cargo run -p aidens-cli -- agent doctor --spec examples/agents/local-coding-agent/agent.json
cargo run -p aidens-cli -- agent run --spec examples/agents/local-coding-agent/agent.json --task examples/agents/local-coding-agent/task.md --sandbox-root examples/agents/local-coding-agent/sandbox --out target/p28/examples/local-coding-agent
cargo run -p aidens-cli -- agent inspect --run target/p28/examples/local-coding-agent
```

Expected local evidence includes run bundle JSON, event logs, receipt logs, material operation receipts, and semantic disclosure blocks. These are local operator artifacts, not canonical domain truth.

## P28 Verification

Use the current verifier:

```bash
bash scripts/verify_current.sh
```

For final strict evidence:

```bash
P28_FINAL_STRICT=1 bash scripts/verify_current.sh
```

Package and replay commands are listed in `P28_COMMANDS.md`. Final package paths are produced under `target/p28/package/` and audit logs under `target/p28/audit/`.

## Existing Config Smoke

```bash
cargo run -p aidens-cli -- profile list
cargo run -p aidens-cli -- profile explain coding-agent
cargo run -p aidens-cli -- status --config examples/aidens.mock.toml
cargo run -p aidens-cli -- provider-check --config examples/aidens.mock.toml
cargo run -p aidens-cli -- tools inspect --config examples/aidens.mock.toml
cargo run -p aidens-cli -- run --config examples/aidens.mock.toml hello
cargo run -p aidens-cli -- receipts list --config examples/aidens.mock.toml
cargo run -p aidens-cli -- package source-smoke --root . --config examples/aidens.mock.toml
bash scripts/check_examples.sh
```

`package source-smoke` checks scaffold generation and a checkout example. It does
not establish a clean install. `package install-smoke` and `package readiness`
remain non-passing until a distribution artifact and its generated app have
been verified in a clean consumer environment.

The scaffold command uses an available AiDENs source checkout. If you moved the
CLI or the checkout, set `AIDENS_SOURCE_DIR` to the absolute path of the checkout's
`AiDENs/crates/aidens` directory before generating the app.

Generated apps ship a `Cargo.lock` derived from the source checkout and must build
with `cargo build --locked`. There are two dependency sources:

- `Path` (default): the generated `Cargo.toml` points at the checkout's absolute
  path. The app needs that checkout to remain in place.
- `Git`: set `AIDENS_GIT_URL` to an explicit remote and `AIDENS_GIT_REV` to the exact
  commit that is the checkout's `HEAD`. The checkout must be clean (no uncommitted
  tracked changes) or generation is refused. The app then depends on the pinned
  commit, not on the checkout's path. No URL is guessed.

This has been demonstrated against a local `file://` remote holding the same tree,
with the checkout moved away. It has not been demonstrated against the hosted
repository history, and it is not a distribution artifact: `package install-smoke`
and `package readiness` remain non-passing.

## Example Truth

- `examples/agents/local-coding-agent` is the primary supported-local AgentSpec fixture.
- `examples/agents/memory-grounded-agent` exercises canonical memory adapter/backpointer evidence; it does not create an AiDENs-local memory truth store.
- `examples/aidens.chat-only.toml` and `examples/aidens.mock.toml` are fixture-supported local mock paths, not cloud support.
- `examples/aidens.ollama.toml` is a local-provider diagnostic path. Ordinary chat can be executable when Ollama is reachable; native tool loop remains false.
- `examples/aidens.openai-unavailable.toml` is an API-provider diagnostic fixture. It should report unavailable or blocked until real hosted-provider boundaries are implemented and tested.

## Known Limits

AiDENs is not production-cloud-ready, broadly autonomous, v11B active, v11C active, or a replacement for canonical memory/governance/kernel/runtime crates. `SUPPORT_PROFILE.md`, `docs/p28/P28_SUPPORT_TRACEABILITY.md`, and `docs/p28/P28_KNOWN_LIMITATIONS_REGISTER.md` are the active P28 support surfaces.
