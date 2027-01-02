# Changelog

## Unreleased

### Added

- `ContextCompactionReceiptV2` with one-parent recursive lineage, monotonic
  generations, explicit supersession, deterministic lineage digests, and
  transitive original-source identities.
- Append-only V2 file-store admission, restart-safe tip recovery, ancestry-aware
  retention, and exact expansion through verified V1/V2 parent chains.
- Governed CLI `compact-v2`, authenticated `finalize-v2`, and two-phase
  `prepare-v2`/`pending-v2`/`activate-v2`/`discard-v2` surfaces for thin host
  adapters; pending receipts are inert until the matching host transcript is
  durably committed.
- Independent V2 evidence HMACs keep exact provenance/source recovery
  authenticated even when only the rebuildable summary projection is damaged.
- Explicit `TokenCounterKind` recorded in compaction receipts.
- `TokenCounterKind::ProviderChatApprox` for provider-style chat overhead estimates without pretending to be a native tokenizer.
- `BudgetMode::{SoftWarn, HardCascade, FailClosed}` for honest budget behavior.
- `ContentKind` classification for JSON, diffs, Rust, Markdown, Cargo output, shell logs, search results, and prose.
- Structured context summary anchors in `SummaryLossReportV1`.
- Content-aware previews for JSON, diffs, Cargo output, and shell logs.
- `MemoryArchiveRecordV1`, `MemorySink`, and `archive_response_to_memory` for honest adapter-owned archival.
- `FileContextStore::expand` and `FileContextStore::search` across saved receipts.
- `FileContextStore::status` and CLI `status --dir` for receipt count, store bytes, tmp cleanup, and index lifecycle visibility.
- CLI subcommands: `compact`, `store`, `expand`, `search`, `status`, and `diff`.
- Deterministic replay/eval example and reusable replay fixture evaluator.
- Local Hermes SQLite replay evaluation script with privacy-preserving aggregate markdown report.
- Same-transcript comparison script with full/head-tail/context-governor baselines and explicit unsupported receipts for Hermes built-in/offline external adapters.
- Historical Hermes coding-task answerability replay with aggregate/hash-only reporting.
- Certification gates now include same-transcript comparison and optional historical answerability.
- `TokenCounterKind::TiktokenCl100k` as a fail-loud native-tokenizer surface; current default build falls back to provider chat approximation with a warning.
- Search-result reducers preserve path/match lines from read/search-style tool output instead of generic shell-log noise.
- Aggressive replay compaction (`aggressive_v1`) that demotes long path/evidence/tool-heavy context to receipt-backed exact fallback instead of preserving it verbatim.
- Whitespace-normalized replay visibility/search scoring so multiline active tasks and exact fallback records match literal probes.
- Hard-cascade budget enforcement now degrades to the protected minimum instead of failing when the requested target is below the minimum viable prompt.
- Architecture, eval, Hermes integration, and complete implementation-plan docs.

### Security

- `scripts/live_eval.py` reads its provider's own `DEEPSEEK_API_KEY`. It used to
  send the value of `OPENAI_API_KEY` to that provider.

### Changed

- Recent messages win over old ones. What is left of the budget goes to the
  newest messages instead of the oldest, and `protect_last_n` is the most that
  stays: the protected messages take at most half of the target, except for the
  newest step, which the agent hasn't read yet.
- A long job keeps as many of its recent steps as there is room for. Short tool
  results, and those that name a file, were counted before any other message, so
  the old ones used up the room and were then dropped together with their calls.
- V2 receipts are always planned to fit their target, in every budget mode,
  because they can't be finalized over it. When a chat is over its target, kept
  messages are let go, oldest first, and listed in the summary. The protected
  beginning and the user's own rules go last.
- There is only ever one summary. A new one takes over what the earlier ones
  listed, instead of keeping each of them word for word.
- Messages stay in the order of the chat. The latest request used to be moved
  behind the work already done for it, which reads like a new request. Steps
  that were summarized for the current request have a list of their own.
- A kept tool step is always whole: its call and all of its results.
- Item lines in the summary name who the text comes from, in place of the
  internal item type and policy.
- `compact-v2`, `prepare-v2` and `activate-v2` read each receipt of the chat
  once instead of two or three times.
- A summary that is over its character or token limit now drops its oldest
  summarized items and says how many, instead of cutting the text at the end,
  which removed the most recent ones. What the user wrote outlives the
  assistant's text, and both outlive tool output.
- Mixed receipt stores now discriminate on `receipt.schema`; V2 cannot be
  silently deserialized and rewritten as V1.
- Existing V1 receipts remain unchanged and require an explicit parent locator
  before their proven exact leaves can seed a V2 bridge.
- V2 authoritative operations require inherited governed descriptors. V1
  verification accepts historical 8-hex fingerprints and legacy key lengths
  without weakening V2's 32-byte key/full-ID requirement.
- Compaction receipts now disclose token counter kind.
- Summary text now includes structured anchors before lossy previews.
- Receipt-only omitted items can still contribute content-kind-aware previews to the recovery summary while exact fallback remains authoritative.
- Hard budget behavior can now refuse rather than silently overflowing.

### Fixed

- The summary always stays a message of its own. Hosts merge a message into the
  one before it when both have the same role. The next pass then no longer knew
  the summary, kept it with the message it was in, and added another one.
- The prompt for a model-written summary contains the earlier summary in full.
  It was cut after 500 characters, so each new one forgot the one before.
- A chat can always be shortened again. Messages that name files, errors or
  rules were kept for ever, and so was every earlier summary, until they alone
  were over the target and each further pass was refused.
- The arguments of tool calls count towards every budget.
- Decisions, acceptance gates and open questions in the summary never come from
  tool output, and those of the assistant say so.
- One line that reads like an instruction no longer empties the whole summary.
  Only that line is withheld, and the receipt's warnings say how many were.
- Shortening two chats at the same moment no longer fails with
  `lineage_index_rebuild_required` for one of them.
- Messages inside `protect_last_n` are never dropped as duplicates. Two
  assistant turns that only call tools have the same empty text, so all but the
  first used to disappear from the recent messages.
- A tool call is never a duplicate of another, whatever text they share.
- Tool calls and their results are kept or summarized together. A result whose
  call was dropped used to be planned as kept, so the loss was not listed.
- Dropped tool calls appear in the summary as the tool and its path, command or
  query, and their arguments are covered by `context_search` and
  `context_expand`. Arguments also count towards the cost of keeping a call.
- An item id that several compactions stored with the same text opens the newest
  copy instead of failing as ambiguous.

### Claim boundary

- No KV-cache compression claim.
- No learned prompt-compression claim.
- No built-in semantic-memory network write claim; memory archival is exposed through an adapter trait.

## 0.1.0

- Initial governed context compaction crate with receipts, exact fallback store, recall filtering, CLI compact mode, and performance harness.
