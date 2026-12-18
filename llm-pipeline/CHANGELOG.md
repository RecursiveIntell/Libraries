# Changelog

## 0.3.0

### Breaking

- `PipelineContext` gains a public `retrieved_context: Vec<RetrievedContextProvenanceV1>` field. Struct literals must include it (or use `PipelineContext::new` / `Default`).
- `ProviderCallReceiptV1` gains the same public field. Receipts written by this version record retrieval provenance on each provider call; empty vectors are omitted from serde output.

### Added

- `RetrievedContextProvenanceV1` and `PipelineContext::with_retrieved_context`.
- Payload events are mirrored to `stack-observation` when a process-wide sink is installed (`ObservationKind` for calls, tokens, retries, parse, transport, and cost). `stack-observation` 0.1.0 is now a required dependency and is not on crates.io yet.
- OpenAI chat completions read `reasoning` / `reasoning_effort` and surface reasoning text when message content is empty.
- `TokenUsage` implements `Serialize` and `Deserialize`.
- Depends on `llm-tool-runtime` 0.2.0.

### Changed

- Repository and homepage point at the public Libraries monorepo. The 0.2.1 crates.io metadata pointed at `RecursiveIntell/llm-pipeline`.

## 0.2.1

- Per-request HTTP timeouts on the provider backends, distinct from the client safety-net timeout.

## 0.2.0

- Provider backends, defensive parsing, streaming, and receipt types for the 0.2 line.

## 0.1.0

- Initial payload chain.
