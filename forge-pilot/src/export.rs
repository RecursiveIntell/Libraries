use crate::error::PilotError;
use forge_engine::{export_bundle, ExperimentEvidenceBundle, ForgeStore};
use forge_memory_bridge::transform_envelope_v3;
use semantic_memory::{MemoryStore, ProjectionImportResult};
use semantic_memory_forge::ExportEnvelopeV3;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundtripResult {
    pub envelope: ExportEnvelopeV3,
    pub import_result: ProjectionImportResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportBootstrapReport {
    pub namespace: String,
    pub forge_bundle_count: usize,
    pub imported_bundle_ids: Vec<String>,
}

pub async fn canonical_roundtrip(
    bundle: &ExperimentEvidenceBundle,
    namespace: &str,
    forge_store: &ForgeStore,
    memory_store: &MemoryStore,
) -> Result<RoundtripResult, PilotError> {
    let envelope = export_bundle(bundle, namespace, forge_store).await?;
    let batch = transform_envelope_v3(&envelope)?;
    let import_result = memory_store.import_projection_batch(&batch).await?;
    Ok(RoundtripResult {
        envelope,
        import_result,
    })
}

/// Canonical export/import of one executor evidence record: the persisted
/// bundle goes through the same `canonical_roundtrip` as loop-produced
/// bundles, under the record's own scope namespace.
pub async fn import_executor_evidence(
    evidence: &crate::forge_executor::ForgeExecutorEvidenceV1,
    forge_store: &ForgeStore,
    memory_store: &MemoryStore,
) -> Result<RoundtripResult, PilotError> {
    let bundle = evidence
        .local_bundle()
        .map_err(|error| PilotError::Other(error.to_string()))?;
    canonical_roundtrip(
        &bundle,
        &evidence.scope_namespace,
        forge_store,
        memory_store,
    )
    .await
}

/// Reopen: find the imported evidence bundle for `run_id` in the memory
/// owner's import log, without re-running anything. `None` if no imported
/// bundle in `namespace` carries that run id.
pub async fn reopen_imported_run(
    memory_store: &MemoryStore,
    namespace: &str,
    run_id: &str,
    limit: usize,
) -> Result<Option<forge_engine::ExperimentEvidenceBundle>, PilotError> {
    for entry in memory_store
        .query_projection_imports(Some(namespace), limit)
        .await?
    {
        let Some(json) = entry.evidence_bundle_json else {
            continue;
        };
        let canonical: semantic_memory_forge::EvidenceBundle = serde_json::from_value(json)
            .map_err(|error| PilotError::Other(format!("imported bundle unreadable: {error}")))?;
        let local =
            forge_engine::ExperimentEvidenceBundle::from_canonical_evidence_bundle(&canonical)?;
        if local.run_id.as_deref() == Some(run_id) {
            return Ok(Some(local));
        }
    }
    Ok(None)
}

pub async fn import_recent_forge_bundles(
    namespace: &str,
    forge_store: &ForgeStore,
    memory_store: &MemoryStore,
    limit: usize,
) -> Result<ImportBootstrapReport, PilotError> {
    let mut bundle_ids = forge_store.list_recent_evidence_bundle_ids(limit)?;
    let forge_bundle_count = bundle_ids.len();
    bundle_ids.reverse();

    let mut imported_bundle_ids = Vec::with_capacity(bundle_ids.len());
    for bundle_id in bundle_ids {
        let bundle_row = forge_store
            .get_evidence_bundle(&bundle_id)?
            .ok_or_else(|| PilotError::Other(format!("missing Forge bundle row {bundle_id}")))?;
        let bundle = bundle_row.local_bundle()?;
        canonical_roundtrip(&bundle, namespace, forge_store, memory_store).await?;
        imported_bundle_ids.push(bundle_id);
    }

    Ok(ImportBootstrapReport {
        namespace: namespace.into(),
        forge_bundle_count,
        imported_bundle_ids,
    })
}
