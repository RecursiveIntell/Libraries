# Release checks and source ownership

Run from a clean Libraries checkout with stable Rust. The four checks below
build disposable consumers. None uploads packages.

```sh
bash scripts/release/check_packages.sh ledger
bash scripts/release/check_packages.sh pipeline
bash scripts/release/check_codecs.sh
bash scripts/release/check_registry.sh
```

## Release order

1. Verify the ledger upgrade against 0.2.1 and publish claim-ledger 0.3.0.
   Follow the ledger migration notes before writing new events. Only release
   semantic-memory-mcp after validating it with the registry copy.
2. Publish stack-observation 0.1.0 before llm-pipeline 0.3.0. A private copy
   of the sink in the pipeline would split process-wide subscriptions.
   Test the Forge receipt sink in the checkout with
   `cargo test -p llm-pipeline --test forge_receipts`. The archive excludes
   this local integration and its path-only dev dependencies.
3. The codec checks exercise candidate packaging and import of identified
   data. These checks do not authorize publication. Keep both old readers
   for historical data until the relevant profile and exact inputs exist.
   The native and GPU implementations in FibQuant beta.4 remain separate.

Use **Verify and publish a crate** on main for one named version at a time.
The release/claim-ledger-v0.3.0 branch is a single-version trigger for
the verified main commit. Jobs require the crates-io environment and a scoped
CARGO_REGISTRY_TOKEN for the chosen package. Never put a token in a file.
Confirm registry availability before starting a dependent release.

## Historical formats

Choose the original producer before verifying a stored digest. For a
boundary-compiler 0.1.1 receipt, import `boundary_compiler::registry_v1`.
This preserves the domain-separated digest, resource receipt, UTF-16 key
ordering and numeric formatting. It shares the workspace duplicate-key
parser and schema refusal. The original workspace root exports and V2
continue to have their own digest inputs. Never retry a rejected receipt
with another algorithm.

For turbo-quant 0.2.3 data, use `TurboCodeWireV1::parse_header` to inspect
the first 46 bytes, then `decode` with an independently selected profile to
check the entire payload. The differential test round-trips a registry
artifact through the Rust reader. It makes no claim about native kernel
performance or numerical parity for other quantizer configurations.

## Standalone snapshots

The source comparison checks files under src, c-kernels and build.rs. Run
`python3 scripts/reconcile_sources.py` with Python 3.12 and curl to compare
pinned public revisions and SHA-256-verified releases. File equality alone
does not establish equivalent features, dependencies, behavior or licensing.

| Standalone repository | Development source in Libraries | Preservation rule |
|---|---|---|
| llm-pipeline | [Pipeline](../../llm-pipeline) | Preserve the 0.2.1 implementation and reader examples. |
| turbo-quant | [TurboQuant](../../turbo-quant) | Preserve the 0.2.3 implementation including native kernels. Review API and version differences before releasing. |
| boundary-compiler | [Compiler](../../boundary-compiler) | Keep the 0.1.1 implementation for reproducibility. Review the new canonicalization surface before releasing. |
| fib-quant | [FibQuant](../../fib-quant) | Historical alpha only. Preserve its licensing notes separately. |
| bitemporal-runtime | [Temporal store](../../bitemporal-runtime) | SQLite uses whole seconds. Keep existing Libraries receipt digests. The standalone value-binding experiment uses a different digest preimage. |
| semantic-memory-forge | [Forge](../../semantic-memory-forge) | Audit search results remain candidates. |
| forge-memory-bridge | [Bridge](../../forge-memory-bridge) | Lifecycle receipts require exact reranking. Keep the current legacy converter. |

The agent graph, MCP servers and application vendor directories have
independent changes or integration constraints. Keep them separate pending
consumer validation. Never replace an application's vendored codec solely
because another package carries the same name.
