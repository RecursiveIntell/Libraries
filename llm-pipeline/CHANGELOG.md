# Changelog

## Unreleased

### Fixed

- `extract_thinking` no longer panics when a `</think>` comes before the first `<think>`. Such a response is taken to start inside a thinking block, because chat templates often supply the opening tag themselves. Every closed thinking block is removed now, not only the first.
- `PayloadOutput::parse_as` returns its error instead of panicking when the quoted value is cut inside a non-ASCII character.

## 0.3.0

### Breaking

- `PipelineContext` gains a public `retrieved_context: Vec<RetrievedContextProvenanceV1>` field. Struct literals must include it or use `PipelineContext::new()` / `Default`.
- `ProviderCallReceiptV1` gains the same public field. Struct literals must include it. Empty vectors are omitted from serde output and missing fields default to empty when reading older receipts.

### Added

- `RetrievedContextProvenanceV1` and `PipelineContext::with_retrieved_context` record retrieval provenance.
- Provider-call receipts record retrieval provenance on each call.
- Payload events are mirrored to `stack-observation` when a process-wide sink is installed. `stack-observation` 0.1.0 is a required dependency and is published.
- OpenAI chat completions read `reasoning` / `reasoning_effort` and surface reasoning text when message content is empty.
- `TokenUsage` implements `Serialize` and `Deserialize`.
- Provider system-prompt authority and unsupported-constraint preflight are preserved; zero temperature is sent explicitly where required.

### Changed

- Per-request HTTP timeouts are distinct from the client safety-net timeout.
- Repository metadata points at the public Libraries monorepo. The 0.2.1 crates.io metadata pointed at `RecursiveIntell/llm-pipeline`.
- Published packages resolve `llm-tool-runtime` through the registry; current package verification resolves 0.1.1.

## 0.2.1

- Per-request HTTP timeouts on provider backends, distinct from the client safety-net timeout.

## 0.2.0

- Provider backends, defensive parsing, streaming, and receipt types for the 0.2 line.

## 0.1.0

- Initial payload chain.
