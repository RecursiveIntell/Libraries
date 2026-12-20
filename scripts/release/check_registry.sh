#!/usr/bin/env bash
# Compare data emitted by the registry releases with the Libraries readers.
set -euo pipefail
cd "$(dirname "$0")/../.."
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp scripts/release/registry_compat.rs "$stage/main.rs"
cat >"$stage/Cargo.toml" <<TOML
[package]
name = "registry-readers"
version = "0.0.0"
edition = "2021"
publish = false

[[bin]]
name = "check"
path = "main.rs"

[dependencies]
old = { package = "boundary-compiler", version = "=0.1.1" }
new = { package = "boundary-compiler", path = "$PWD/boundary-compiler" }
turbo = { package = "turbo-quant", version = "=0.2.3" }
local = { package = "turbo-quant", path = "$PWD/turbo-quant" }
serde_json = "1"
TOML
cargo run --manifest-path "$stage/Cargo.toml"
