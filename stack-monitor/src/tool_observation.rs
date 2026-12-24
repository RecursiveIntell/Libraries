//! Collector-backed `llm-tool-runtime` receipt adapter.

use async_trait::async_trait;
use llm_tool_runtime::{ToolError, ToolErrorClass, ToolReceipt, ToolReceiptPhase, ToolReceiptSink};
use stack_observation::{
    Correlation, LifecycleStatus, ObservationEnvelope, ObservationKind, Provenance,
};
use std::sync::atomic::{AtomicU64, Ordering};

/// Converts canonical tool receipts into metadata-only observations.
pub struct ToolObservationSink {
    client: crate::MonitorClient,
    producer_id: String,
    sequence: AtomicU64,
}

impl ToolObservationSink {
    /// Create a collector-backed tool receipt sink.
    pub fn new(client: crate::MonitorClient, producer_id: impl Into<String>) -> Self {
        Self {
            client,
            producer_id: producer_id.into(),
            sequence: AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl ToolReceiptSink for ToolObservationSink {
    // Best-effort telemetry, not a durable receipt store. The runtime only hands
    // receipts to a sink for durable tools, so refusing here would mean this
    // sink never observed anything.
    async fn health_check(&self) -> Result<(), ToolError> {
        Ok(())
    }

    async fn mark_unresolved(&self, _preflight_receipt_id: &str) -> Result<(), ToolError> {
        Err(ToolError::new(
            ToolErrorClass::ReceiptPersistence,
            "telemetry sink keeps no receipts to mark unresolved",
        ))
    }

    async fn persist(&self, receipt: &ToolReceipt) -> Result<(), ToolError> {
        // The preflight receipt precedes execution; reporting it would record a
        // completion for a tool that has not run.
        if receipt.phase == ToolReceiptPhase::Preflight {
            return Ok(());
        }
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let mut observation = ObservationEnvelope::metadata(
            self.producer_id.clone(),
            "llm-tool-runtime",
            "tool-receipt-sink",
            sequence,
            ObservationKind::Tool,
            if receipt.error_class.is_some() {
                LifecycleStatus::Failed
            } else {
                LifecycleStatus::Completed
            },
            format!("tool '{}' completed", receipt.tool_name),
        );
        observation.provenance = Provenance::Canonical;
        observation.correlation = Correlation {
            run_id: Some(receipt.tool_run_id.clone()),
            trace_id: Some(receipt.trace_ctx.trace_id.clone()),
            parent_span_id: receipt.trace_ctx.parent_id.clone(),
            attempt_id: Some(receipt.attempt_id.to_string()),
            trial_id: Some(receipt.trial_id.to_string()),
            request_id: receipt.provider_call_id.clone(),
            ..Correlation::default()
        };
        let _ = self.client.try_emit(observation);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm_tool_runtime::{ToolApprovalState, ToolBackendKind, ToolPlannerStage, ToolRetryOwner};
    use stack_ids::{AttemptId, ContentDigest, TraceCtx, TrialId};

    fn receipt(phase: ToolReceiptPhase) -> ToolReceipt {
        ToolReceipt {
            receipt_id: "receipt-1".into(),
            tool_name: "echo".into(),
            tool_version: "1".into(),
            backend_kind: ToolBackendKind::LocalFunction,
            input_digest: ContentDigest::compute(b"input"),
            output_digest_or_refs: serde_json::Value::Null,
            policy_hash: ContentDigest::compute(b"policy"),
            approval_state: ToolApprovalState::Approved,
            phase,
            resolution: Default::default(),
            authority_lineage: Vec::new(),
            host_identity: "host".into(),
            started_at: "2026-12-24T00:00:00Z".into(),
            finished_at: "2026-12-24T00:00:01Z".into(),
            trace_ctx: TraceCtx::generate(),
            attempt_id: AttemptId::new("attempt-1"),
            trial_id: TrialId::new("trial-1"),
            planner_stage: ToolPlannerStage::Execution,
            deadline: None,
            workload_class: None,
            budget_context: None,
            parent_receipt_id: None,
            preflight_receipt_id: None,
            family_receipt_id: None,
            replay_parent_receipt_id: None,
            remote_oracle_lease_id: None,
            remote_slice_result_id: None,
            attestation_envelope_id: None,
            cross_runtime_replay_ticket_id: None,
            error_class: None,
            retry_owner: ToolRetryOwner::ForgeOrchestration,
            replay_link: None,
            tool_run_id: "run-1".into(),
            provider_call_id: None,
        }
    }

    #[test]
    fn preflight_receipts_are_not_reported_as_completions() {
        let _guard = crate::test_support::global_sink_guard();
        let store = crate::ActivityStore::open(":memory:").unwrap();
        let (client, collector) = crate::start_collector(store.clone(), 8);
        let sink = ToolObservationSink::new(client, "sink-test");
        let runtime = tokio::runtime::Runtime::new().unwrap();

        runtime.block_on(async {
            sink.health_check().await.unwrap();
            sink.persist(&receipt(ToolReceiptPhase::Preflight))
                .await
                .unwrap();
            sink.persist(&receipt(ToolReceiptPhase::Outcome))
                .await
                .unwrap();
            assert!(sink.mark_unresolved("receipt-1").await.is_err());
        });

        collector.shutdown();
        assert_eq!(
            store.observation_count_for_producer("sink-test").unwrap(),
            1
        );
    }
}
