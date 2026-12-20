#!/usr/bin/env bash
# Test the exact Cargo archives outside the checkout. Never uploads a package.
set -euo pipefail
cd "$(dirname "$0")/../.."
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
case "$CARGO_TARGET_DIR" in /*) ;; *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
unpack() {
  tar -xzf "$CARGO_TARGET_DIR/package/$1.crate" -C "$stage"
}
case "${1:-}" in
  ledger)
    cargo publish --locked --dry-run -p claim-ledger
    cargo package --locked -p claim-ledger
    unpack claim-ledger-0.3.0
    cp scripts/release/ledger_compat.rs "$stage/main.rs"
    cd "$stage"
    cat >Cargo.toml <<'TOML'
[package]
name = "ledger-compatibility"
version = "0.0.0"
edition = "2021"
publish = false

[[bin]]
name = "compat"
path = "main.rs"

[dependencies]
old = { package = "claim-ledger", version = "=0.2.1" }
new = { package = "claim-ledger", path = "claim-ledger-0.3.0" }
TOML
    cargo run --bin compat
    cargo test --all-targets --manifest-path claim-ledger-0.3.0/Cargo.toml
    ;;
  pipeline)
    cargo package -p stack-observation -p llm-pipeline
    unpack stack-observation-0.1.0
    unpack llm-pipeline-0.3.0
    cd "$stage/llm-pipeline-0.3.0"
    # Only the new observation contract is staged. All other crates must
    # resolve from the public index, including the released tool runtime.
    printf '\n[patch.crates-io]\nstack-observation = { path = "../stack-observation-0.1.0" }\n' >> Cargo.toml
    cargo check --all-features --lib
    cargo test --all-features --lib
    ;;
  *) echo "usage: $0 ledger|pipeline" >&2; exit 2 ;;
esac
