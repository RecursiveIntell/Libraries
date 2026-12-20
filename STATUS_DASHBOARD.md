# Status dashboard

**Last refreshed:** 2026-12-20 (from a direct audit of the repository at `ffbd5d1b4`)

## Snapshot

- Active baseline: `origin/main` at `ffbd5d1b4faecbc008d3bc274bfe0749c93aa7ff` (2026-12-20; PR #190 reconcile batch).
- Gate authority: `scripts/release_gate_set.py`, invoked by `make gate` (`scripts/run_release_gates.py`).
- Proof ledger: `STATUS_EVIDENCE_MANIFEST.json` — a **release snapshot** bound to the source commit, tree hash, `Cargo.lock` hash, toolchain and platform recorded in its `source_binding` block. The checked-in manifest is bound to an earlier commit (`aa827af7e`, 2026-09-04); it is expected to reject a later arbitrary HEAD. See "Gate model" below.
- CI surface: `.github/workflows/ci.yml` (13 jobs on `main` at the audited commit: hardening release gate, receipt foundation, workspace matrix for root / AiDENs / Primitives / poly-kv, semantic-memory feature lanes, scr-runtime-compression codec lanes).
- Supported release-lane crates: the 17 crates in `support_lane.toml` / `SUPPORT_PROFILE.md` (a narrow release-facing set, not the whole workspace).
- Workspaces in this repository (counts observed at the audited commit):
  - root Cargo workspace: 71 members
  - `AiDENs/`: 35 members
  - `Primitives/`: 10 members (nested workspace)
  - `poly-kv/`: 4 members (nested workspace)
  - `scr-runtime/`, `context-governor/`, and standalone crates (`cea-graph`, `constitutive-witness`, `pilot-bridge`, `recursive-kernel-demo`): separate manifests
  - `semantic-memory-mcp`: Git submodule pinned to `1a6ff6a6`

## Observed proof state at the audited commit

- `cargo fmt --all -- --check`: pass (direct toolchain, rustc 1.100.0).
- `cargo check --workspace --all-targets`: pass (0 errors; warnings recorded in the audit).
- `cargo deny --locked check advisories`: pass under the deferral policy in `deny.toml`.
- Repository truth scripts (`check_pack_truth`, `check_repo_surface`, `check_doc_truth`, `check_manifest_truth`, schema registry, panic audit, mirror discipline, hotspot budgets, public type drift, archive manifest, public API docs, schema compatibility): pass locally on the audited commit.
- `python3 scripts/run_release_gates.py` (`make gate`): **fails on a clean checkout of the audited HEAD** because the checked-in manifest is bound to an older source/environment (6 mismatch findings). This is the manifest's designed check, not a build failure. The manifest is refreshed at a release/closeout commit by `scripts/record_release_evidence.py` (Task 8.2 of the current remediation plan).

## Gate model (generation vs verification)

`make gate` is a read-only verifier of the recorded evidence. It rejects stale source, `Cargo.lock`, workspace inventory, toolchain or platform bindings. It does not regenerate evidence and must not be relabeled green when those bindings differ.

Evidence generation is separate: `scripts/record_release_evidence.py` runs the selected commands and writes `STATUS_EVIDENCE_MANIFEST.json`. The CI `hardening-gate` job runs that recorder in the same job before invoking `make gate`; that is an in-job evidence refresh for the PR checkout, not independent verification of a previously published receipt. Publishing evidence for a release commit is a separate, deliberate step taken at closeout.

A failing `make gate` on an arbitrary newer HEAD therefore means "the checked-in snapshot is not bound to this HEAD", and the response is either to verify at the recorded commit or to re-record deliberately at a chosen closeout commit — not to weaken the gate or bypass it.

## Current remediation program (2026-12-20)

A full repository audit (static crate-by-crate review plus a mechanical baseline) and an operator-approved remediation program are in progress as of 2026-12-20. The program is tracked outside the repository in the operator's audit/remediation workspace; its scope includes:

- containment fixes in `agent-guard`, `check-runner`, `kernel-oracles`, `llm-pipeline` and `agent-graph`/`agent-graph-mcp`
- versioned/schema-compatible canonical-digest repair (`stack-ids` and downstream consumers)
- reconciliation of published crate sources (six crate names currently diverge from `main`)
- workspace hygiene, lint-law coverage, metadata and test-floor work

Until those changes land, the checked-in proof snapshot and this dashboard describe only the audited commit above. No claim is made here about unpublished work.

## Historical closeout (superseded)

Earlier revisions of this dashboard described the `2026-03-30-hardening-closeout` lane (`PACK-001`…`ROOT-001`, V25/V27/V28 governance packs). Those items are retained in `docs/archive/` and the dated audit packs at the repository root for history; they are not the current state and are not maintained as open work.
