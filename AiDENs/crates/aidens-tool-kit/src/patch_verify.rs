//! `aidens:patch-verify:1` — validate a model-proposed patch through the owner
//! verdict-revalidation ledger.
//!
//! Ownership: this module owns no verdict logic. It forwards the request to
//! `verdict-revalidation::RevalidatingLedger` (which owns caching, dependency
//! revalidation and rerun) and `patch-verdict-ledger` (which owns the verdict
//! identity and the receipted chain). The adapter only shapes input and output.
//!
//! Execution is fail-closed:
//! - the default [`PatchVerifier::refusing`] never executes anything;
//! - [`PatchVerifier::container`] asks `check-runner` for a container backend
//!   and refuses with a typed failure if none is available. It never falls back
//!   to the host;
//! - the trusted host-dev configuration exists only inside `#[cfg(test)]`.
//!
//! A cache hit or a recorded verdict is not containment evidence. The output
//! states the requested basis and says containment is not established.

use check_runner::BackendConfig;
use llm_patch_loop::{Execution, LoopConfig};
use patch_verdict_ledger::Outcome;
use serde_json::json;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use verdict_revalidation::{DeclaredDep, RevalidatingLedger, RevalidationError};

use super::*;

pub(crate) const PATCH_VERIFY_TOOL_ID: &str = "aidens:patch-verify:1";

/// Verification configuration held by one registered `patch-verify` tool.
///
/// Owns a [`RevalidatingLedger`] shared across that tool's invocations, so a
/// repeated patch can be answered from the owner cache. Each registry gets its
/// own ledger; no verdict is shared between registries.
#[derive(Clone)]
pub struct PatchVerifier {
    config: LoopConfig,
    declared_deps: Arc<Vec<DeclaredDep>>,
    ledger: Arc<Mutex<RevalidatingLedger>>,
}

impl fmt::Debug for PatchVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PatchVerifier")
            .field("requested_basis", &self.requested_basis())
            .field("declared_deps", &self.declared_deps.len())
            .finish_non_exhaustive()
    }
}

impl PatchVerifier {
    /// Refuses to execute anything. This is the default and the only
    /// configuration reachable without an explicit choice.
    pub fn refusing() -> Self {
        Self::with_config(LoopConfig::default())
    }

    /// Execute the check only inside a container chosen by `check-runner`.
    /// When no container runtime is usable the verification fails closed with
    /// a typed containment failure; it never runs on the host.
    pub fn container(backend: BackendConfig) -> Self {
        Self::with_config(LoopConfig::container(backend))
    }

    /// Declare dependencies the cache key does not cover (for example a file
    /// outside the project). A changed or missing dependency forces a named rerun.
    pub fn with_declared_dependencies(mut self, deps: Vec<DeclaredDep>) -> Self {
        self.declared_deps = Arc::new(deps);
        self
    }

    fn with_config(config: LoopConfig) -> Self {
        Self {
            config,
            declared_deps: Arc::new(Vec::new()),
            ledger: Arc::new(Mutex::new(RevalidatingLedger::default())),
        }
    }

    /// The execution basis this verifier requested. This is a request, not
    /// evidence of what ran.
    pub fn requested_basis(&self) -> &'static str {
        match &self.config.execution {
            Execution::Refuse => "refuse",
            Execution::Container(_) => "container",
            Execution::UnsandboxedHost(_) => "unsandboxed_host",
        }
    }

    /// Trusted host-dev configuration for tests only. It executes the patched
    /// check on the host and is not reachable from any public API.
    #[cfg(test)]
    pub(crate) fn trusted_host_dev_for_tests(deps: Vec<DeclaredDep>) -> Self {
        Self::with_config(LoopConfig::unsandboxed_host_dev()).with_declared_dependencies(deps)
    }
}

fn failure(reason: &str, message: String, output: serde_json::Value) -> anyhow::Error {
    anyhow::Error::new(ReceiptBearingToolFailure {
        message,
        reason_code: reason.into(),
        output,
    })
}

fn classify_evaluation_error(error: RevalidationError) -> anyhow::Error {
    let message = error.to_string();
    let reason = if message.contains("Containment(") {
        "patch-verify-containment-unavailable"
    } else {
        "patch-verify-failed-closed"
    };
    failure(
        reason,
        message.clone(),
        json!({
            "tool_id": PATCH_VERIFY_TOOL_ID,
            "outcome": "failed-closed",
            "reason": message,
            "mutates_files": false,
        }),
    )
}

/// Run one verification. Returns the owner's verdict with revalidation metadata.
pub(crate) async fn patch_verify(
    sandbox_root: &Path,
    verifier: &PatchVerifier,
    input: &Value,
) -> anyhow::Result<Value> {
    let raw_patch = input
        .get("raw_patch")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("patch-verify input requires string field 'raw_patch'"))?;

    if matches!(verifier.config.execution, Execution::Refuse) {
        return Err(failure(
            "patch-verify-execution-refused",
            "patch-verify refused: no execution backend configured (default Refuse); nothing was run"
                .into(),
            json!({
                "tool_id": PATCH_VERIFY_TOOL_ID,
                "outcome": "refused",
                "requested_basis": "refuse",
                "mutates_files": false,
            }),
        ));
    }

    // A container request must name an image. An empty image is a missing
    // containment configuration: refuse before any run, so the failure is
    // typed and never cached as a verdict.
    if let Execution::Container(backend) = &verifier.config.execution {
        if backend.rust_image.trim().is_empty() {
            return Err(failure(
                "patch-verify-containment-unavailable",
                "patch-verify containment unavailable: container request has no image configured; nothing was run"
                    .into(),
                json!({
                    "tool_id": PATCH_VERIFY_TOOL_ID,
                    "outcome": "failed-closed",
                    "requested_basis": "container",
                    "containment_evidence": "not-established",
                    "mutates_files": false,
                }),
            ));
        }
    }

    let mut ledger = verifier.ledger.lock().await;
    let entries_before = ledger.ledger.entries.len();

    let first = ledger
        .evaluate(
            sandbox_root,
            raw_patch,
            &verifier.declared_deps,
            &verifier.config,
        )
        .await
        .map_err(classify_evaluation_error)?;
    let requires_rerun = first.requires_rerun;
    let changed_inputs = first.changed_inputs.clone();

    let (report, rerun_performed) = if requires_rerun {
        let redone = ledger
            .rerun(
                sandbox_root,
                raw_patch,
                &verifier.declared_deps,
                &verifier.config,
            )
            .await
            .map_err(classify_evaluation_error)?;
        (redone, true)
    } else {
        (first, false)
    };

    // Cache hit: no check run and no new ledger entries.
    let from_cache = !rerun_performed && ledger.ledger.entries.len() == entries_before;

    let Some(outcome) = report.fresh_outcome.clone() else {
        return Err(failure(
            "patch-verify-failed-closed",
            "patch-verify: revalidation produced no fresh outcome".into(),
            json!({ "tool_id": PATCH_VERIFY_TOOL_ID, "outcome": "failed-closed", "mutates_files": false }),
        ));
    };

    let (outcome_name, detail) = match &outcome {
        Outcome::Passed => ("passed", json!({})),
        Outcome::Failed { effect_hashes } => ("failed", json!({ "effect_hashes": effect_hashes })),
        Outcome::Rejected(why) => ("rejected", json!({ "reason": why })),
    };

    let mut output = json!({
        "tool_id": PATCH_VERIFY_TOOL_ID,
        "outcome": outcome_name,
        "from_cache": from_cache,
        "requires_rerun": requires_rerun,
        "rerun_performed": rerun_performed,
        "changed_inputs": changed_inputs,
        "graph_decision": format!("{:?}", report.graph_decision),
        "evaluation_key": report.key.to_string(),
        "requested_basis": verifier.requested_basis(),
        "containment_evidence": "not-established",
        "receipt_label_note": "the owner receipt label 'sandboxed_check_run' is not containment evidence",
        "mutates_files": false,
    });
    if let (Some(map), Some(extra)) = (output.as_object_mut(), detail.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    Ok(output)
}
