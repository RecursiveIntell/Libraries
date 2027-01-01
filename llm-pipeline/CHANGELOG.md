# Changelog

## Unreleased

### Fixed

- `extract_thinking` no longer panics when a `</think>` comes before the first `<think>`. Such a response is taken to start inside a thinking block, because chat templates often supply the opening tag themselves. Every closed thinking block is removed now, not only the first.
- Parallel calls that share one `ExecCtx` with a token budget no longer hang. Once the budget is used up, further calls and retries fail with `BudgetExceeded` without being sent.
- `PipelineLimits::max_tokens_per_call` reaches the provider. It was dropped by every backend.
- `LlmCall::with_timeout` with more time than `PipelineLimits::request_timeout` gives the call that time.
- The Ollama and OpenAI backends report a connection failure as `PipelineError::Request`, so that transport retries cover it.
- The Anthropic backend returns `PipelineError::HttpError` for an unsuccessful status. A rate limit, an overload or a wrong key came back as a successful empty answer. Status 529 (overloaded) is among the retryable ones now.
- A stream in which the provider reports an error, or that ends before the provider marked the answer as complete, is an error now. It passed for a complete, shorter answer.
- Streamed text keeps characters that are split between two network chunks. They turned into `�`.
- `Pipeline::execute_streaming` delivers the tokens that arrive together with the end of an answer.
- Streamed OpenAI and Anthropic answers report their token usage, so the token budget is charged for them. The OpenAI backend asks for it with `stream_options`, and repeats the request without if the server refuses that field.
- `ToolLoopChoice::Required` requires the tool until it has run once, and then lets the model answer. The tool was forced in every round, so it ran `max_round_trips` times and the loop then failed.
- A tool loop answers a call to an unknown tool, unreadable arguments and a second call in one round (when parallel calls are off) with an error that the model can react to. They ended the loop.
- Tool loops retry a request whose connection failed, within `BackoffConfig`.
- `PayloadOutput::parse_as` returns its error instead of panicking when the quoted value is cut inside a non-ASCII character.

### Added

- `ToolLoopRunner::run_openai_responses_recording` and `run_ollama_recording` add each tool call to a list of the caller's as soon as it has run, so that the caller still knows what took effect when the loop fails.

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
