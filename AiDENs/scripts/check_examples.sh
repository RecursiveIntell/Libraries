#!/usr/bin/env bash
set -euo pipefail

cargo run -q -p aidens-cli -- package examples --root . >/dev/null
cargo run -q -p aidens-cli -- package source-smoke --root . --config examples/aidens.mock.toml >/dev/null
profiles="$(cargo run -q -p aidens-cli -- profile list)"
for profile in chat-only coding-agent memory-agent autonomous-daemon research-workbench
do
  grep -q "^${profile}" <<<"$profiles"
  explanation="$(cargo run -q -p aidens-cli -- profile explain "$profile")"
  grep -q "$profile" <<<"$explanation"
  grep -Eq 'provider_required=|No risky capabilities|permit_required' <<<"$explanation"
done
cargo run -q -p aidens-cli -- status --config examples/aidens.mock.toml >/dev/null
cargo run -q -p aidens-cli -- doctor --config examples/aidens.mock.toml >/dev/null
cargo run -q -p aidens-cli -- tools inspect --config examples/aidens.mock.toml >/dev/null
cargo run -q -p aidens-cli -- inspect-tools --config examples/aidens.mock.toml >/dev/null
cargo run -q -p aidens-cli -- memory status --config examples/aidens.memory.toml >/dev/null

for config in \
  examples/aidens.chat-only.toml \
  examples/aidens.mock.toml \
  examples/aidens.disabled.toml \
  examples/aidens.ollama.toml \
  examples/aidens.openai-unavailable.toml \
  examples/aidens.memory.toml \
  examples/aidens.daemon.toml \
  examples/aidens.research.toml \
  examples/aidens.desktop.toml
do
  cargo run -q -p aidens-cli -- provider-check --config "$config" >/dev/null
done

mock_provider="$(cargo run -q -p aidens-cli -- provider-check --config examples/aidens.mock.toml)"
grep -q '"provider": "mock"' <<<"$mock_provider"
grep -q '"executable": true' <<<"$mock_provider"
grep -q '"native_tool_loop": false' <<<"$mock_provider"
grep -q '"structured_output": true' <<<"$mock_provider"

openai_provider="$(cargo run -q -p aidens-cli -- provider-check --config examples/aidens.openai-unavailable.toml)"
grep -q '"provider": "openai"' <<<"$openai_provider"
grep -q '"executable": false' <<<"$openai_provider"
grep -q '"route": "unavailable"' <<<"$openai_provider"
grep -q '"native_tool_loop": false' <<<"$openai_provider"
grep -q '"structured_output": false' <<<"$openai_provider"

ollama_provider="$(cargo run -q -p aidens-cli -- provider-check --config examples/aidens.ollama.toml)"
grep -q '"provider": "ollama"' <<<"$ollama_provider"
grep -q '"native_tool_loop": false' <<<"$ollama_provider"
grep -q '"structured_output": false' <<<"$ollama_provider"

cargo run -q -p aidens-cli -- plan validate --config examples/aidens.mock.toml >/dev/null
for config in \
  examples/aidens.memory.toml \
  examples/aidens.daemon.toml \
  examples/aidens.research.toml \
  examples/aidens.desktop.toml
do
  cargo run -q -p aidens-cli -- plan validate --config "$config" >/dev/null
done
cargo run -q -p aidens-cli -- run --config examples/aidens.mock.toml hello >/dev/null
cargo run -q -p aidens-cli -- receipts list --config examples/aidens.mock.toml >/dev/null

generated_root="target/p14-example-fixtures"
rm -rf "$generated_root"
mkdir -p "$generated_root"
cargo run -q -p aidens-cli -- new coding-agent "$generated_root/generated-coding-agent" >/dev/null
cargo test --manifest-path "$generated_root/generated-coding-agent/Cargo.toml" >/dev/null

# Gate 010: the generated app must read the file it is ASKED for, not a fixed one.
# Sentinels are random per run so a hard-coded answer cannot pass.
app="$generated_root/generated-coding-agent"
sent_toml="$(python3 -c 'import secrets;print(secrets.token_hex(10))')"
sent_readme="$(python3 -c 'import secrets;print(secrets.token_hex(10))')"
printf '\n# %s\n' "$sent_toml" >>"$app/Cargo.toml"
printf '\n%s\n' "$sent_readme" >>"$app/README.md"
out_toml="$(cargo run -q --manifest-path "$app/Cargo.toml" -- "read Cargo.toml")"
out_readme="$(cargo run -q --manifest-path "$app/Cargo.toml" -- "read README.md")"
# NB: `! cmd` is exempt from `set -e`, so every negative check uses an explicit exit.
grep -Fq "$sent_toml" <<<"$out_toml" || { echo "gate010: Cargo.toml request did not return Cargo.toml bytes" >&2; exit 1; }
grep -Fq "$sent_readme" <<<"$out_readme" || { echo "gate010: README.md request did not return README.md bytes" >&2; exit 1; }
if grep -Fq "$sent_readme" <<<"$out_toml"; then echo "gate010: Cargo.toml request returned README.md bytes" >&2; exit 1; fi
if grep -Fq "$sent_toml" <<<"$out_readme"; then echo "gate010: README.md request returned Cargo.toml bytes" >&2; exit 1; fi
# A refused read (absent file) and a traversal attempt must exit nonzero and leak nothing.
printf 'outside-%s\n' "$sent_readme" >"$generated_root/outside-$sent_toml.txt"
for bad in "absent-$sent_toml.txt" "../outside-$sent_toml.txt" "$PWD/$generated_root/outside-$sent_toml.txt"; do
  if bad_out="$(cargo run -q --manifest-path "$app/Cargo.toml" -- "read $bad" 2>/dev/null)"; then
    echo "gate010: 'read $bad' exited 0" >&2; exit 1
  fi
  if grep -Fq "outside-$sent_readme" <<<"$bad_out"; then echo "gate010: 'read $bad' leaked outside bytes" >&2; exit 1; fi
done
if cargo run -q --manifest-path "$app/Cargo.toml" -- >/dev/null 2>&1; then echo "gate010: empty request exited 0" >&2; exit 1; fi

echo "Example compile/test smoke passed."
