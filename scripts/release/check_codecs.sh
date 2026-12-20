#!/usr/bin/env bash
# Assemble a disposable packaging workspace across the nested Cargo boundary.
set -euo pipefail
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/poly-kv/crates"
mkdir -p "$stage/fib-quant"
tar --exclude=target -cf - fib-quant | tar -xf - -C "$stage/"
tar --exclude=target -cf - poly-kv/crates/{quant-codec-core,poly-kv} | tar -xf - -C "$stage/"
cp scripts/release/codec_compat.rs "$stage/main.rs"
cd "$stage"
cat >Cargo.toml <<'TOML'
[workspace]
resolver = "2"
members = ["fib-quant", "poly-kv/crates/*"]

[workspace.package]
repository = "https://github.com/RecursiveIntell/Libraries"

[package]
name = "codec-compatibility"
version = "0.0.0"
edition = "2021"
publish = false

[[bin]]
name = "compat"
path = "main.rs"

[dependencies]
beta = { package = "fib-quant", version = "=0.1.0-beta.4" }
candidate = { package = "fib-quant", path = "fib-quant" }
serde_json = "1"
TOML
cargo package -p fib-quant@0.2.0-alpha.1 -p quant-codec-core -p poly-kv --all-features
cargo run --bin compat
