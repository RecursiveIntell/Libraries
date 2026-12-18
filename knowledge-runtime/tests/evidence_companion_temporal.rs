#![allow(deprecated, clippy::expect_used)]

use agent_evidence_workbench::evidence::{
    bundle_for_claim_with_bindings, verify_evidence_binding, BindingError, SourceVersionIdentity,
};
use agent_evidence_workbench::{AgentClaim, ClaimStatus, EvidenceItem, EvidenceKind};
use claim_ledger::sha256_bytes;
use forge_memory_bridge::{transform_envelope_v3, ProjectionImportBatchV3};
use knowledge_runtime::adapters::semantic_memory::SemanticMemoryAdapter;
use knowledge_runtime::config::ProjectionConfig;
use knowledge_runtime::{KnowledgeRuntime, RuntimeConfig, Scope};
use semantic_memory::{MemoryConfig, MemoryError, MemoryStore, MockEmbedder, SearchSource};
use semantic_memory_forge::{
    ExportClaim, ExportEnvelopeV1, ExportEnvelopeV2, ExportEnvelopeV3, ExportEvidenceRef,
    ExportRecord, EXPORT_ENVELOPE_V1_SCHEMA,
};
use stack_ids::{ClaimId, ClaimVersionId, EntityId, EnvelopeId, ScopeKey};
use tempfile::TempDir;

const JAN_1: &str = "2026-01-01T00:00:00Z";
const JAN_10: &str = "2026-01-10T00:00:00Z";
const JAN_15: &str = "2026-01-15T00:00:00Z";
const FEB_1: &str = "2026-02-01T00:00:00Z";
const QUERY: &str = "cedar deployment";

fn open_store(dir: &TempDir) -> MemoryStore {
    let config = MemoryConfig {
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let embedder = MockEmbedder::new(config.embedding.dimensions);
    MemoryStore::open_with_embedder(config, Box::new(embedder)).expect("local fixture store")
}

fn batch(
    namespace: &str,
    version: &str,
    content: &str,
    interval: (&str, Option<&str>),
    supersedes: Option<&str>,
) -> ProjectionImportBatchV3 {
    let scope = ScopeKey::namespace_only(namespace);
    let records = vec![
        ExportRecord::Claim(ExportClaim {
            claim_id: Some(ClaimId::new(format!("claim-{namespace}"))),
            claim_version_id: Some(ClaimVersionId::new(version)),
            subject_entity_id: EntityId::new("cedar-service"),
            predicate: "deployment_status".into(),
            object_anchor: serde_json::json!(content),
            valid_from: Some(interval.0.into()),
            valid_to: interval.1.map(str::to_owned),
            confidence: 0.9,
            content: content.into(),
            projection_family: "forge_verification".into(),
            supersedes_claim_id: None,
            supersedes_claim_version_id: supersedes.map(ClaimVersionId::new),
            metadata: None,
        }),
        ExportRecord::EvidenceRef(ExportEvidenceRef {
            claim_id: ClaimId::new(format!("claim-{namespace}")),
            claim_version_id: Some(ClaimVersionId::new(version)),
            fetch_handle: format!("fixture://{namespace}/{version}"),
            source_authority: "forge".into(),
            metadata: None,
        }),
    ];
    let digest =
        ExportEnvelopeV1::compute_digest("forge", &scope, &records).expect("fixture export digest");
    // The legacy structs construct test inputs only. The store sees a canonical V3 batch.
    let export = ExportEnvelopeV1 {
        envelope_id: EnvelopeId::new(format!("env-{version}")),
        schema_version: EXPORT_ENVELOPE_V1_SCHEMA.into(),
        content_digest: digest,
        source_authority: "forge".into(),
        scope_key: scope,
        trace_ctx: None,
        exported_at: "2026-04-01T12:00:00Z".into(),
        records,
    };
    let v3 = ExportEnvelopeV3::try_from(ExportEnvelopeV2::from(export)).expect("V3 fixture export");
    transform_envelope_v3(&v3).expect("canonical bridge transform")
}

async fn imported_at(store: &MemoryStore, namespace: &str, version: &str) -> String {
    let envelope = format!("env-{version}");
    store
        .query_projection_imports(Some(namespace), 10)
        .await
        .expect("import receipts")
        .into_iter()
        .find(|row| row.source_envelope_id.as_str() == envelope)
        .expect("receipt for fixture envelope")
        .imported_at
}

fn strict_runtime(store: MemoryStore) -> KnowledgeRuntime {
    let config = RuntimeConfig {
        default_scope: Scope::new("pilot"),
        strict_temporal: true,
        strict_scope: true,
        projection: ProjectionConfig {
            import_staleness_threshold_secs: 0,
            ..Default::default()
        },
        query: Default::default(),
        entity: Default::default(),
    };
    KnowledgeRuntime::new(config, SemanticMemoryAdapter::new(store)).expect("strict config")
}

async fn assert_view(
    rt: &KnowledgeRuntime,
    namespace: &str,
    valid: &str,
    recorded: &str,
    expected: &[&str],
) {
    let scope = Scope::new(namespace);
    let (hits, trace) = rt
        .query_temporal(QUERY, Some(&scope), valid, recorded)
        .await
        .expect("eligible scoped projection query");
    assert_eq!(trace.temporal_mode.as_deref(), Some("exact"));
    assert_eq!(trace.valid_as_of.as_deref(), Some(valid));
    assert_eq!(trace.recorded_as_of.as_deref(), Some(recorded));
    assert_eq!(trace.merged_result_count, hits.len());
    assert_eq!(trace.scope, scope.key());
    assert!(trace.widenings.is_empty());
    let ids: Vec<_> = hits
        .iter()
        .map(|hit| match &hit.source {
            SearchSource::Projection {
                projection_kind,
                projection_id,
                scope_key,
                ..
            } => {
                assert_eq!(projection_kind, "claim_version");
                assert_eq!(*scope_key, scope.key());
                projection_id.as_str()
            }
            other => panic!("expected projection claim, got {other:?}"),
        })
        .collect();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn closed_and_open_intervals_keep_both_clocks_and_scope_after_reopen() {
    let dir = TempDir::new().expect("temporary local database directory");
    let store = open_store(&dir);
    for input in [
        batch(
            "pilot",
            "old",
            "cedar deployment stable",
            (JAN_1, Some(JAN_15)),
            None,
        ),
        batch(
            "pilot",
            "new",
            "cedar deployment degraded",
            (JAN_15, None),
            Some("old"),
        ),
        batch(
            "other",
            "other",
            "cedar deployment stable",
            (JAN_1, None),
            None,
        ),
    ] {
        store
            .import_projection_batch(&input)
            .await
            .expect("canonical V3 import");
    }
    let old_at = imported_at(&store, "pilot", "old").await;
    let new_at = imported_at(&store, "pilot", "new").await;
    let other_at = imported_at(&store, "other", "other").await;
    let parse =
        |value: &str| chrono::DateTime::parse_from_rfc3339(value).expect("receipt timestamp");
    assert!(parse(&old_at) < parse(&new_at) && parse(&new_at) < parse(&other_at));
    let rt = strict_runtime(store.clone());
    // Same valid cutoff, different recorded cutoff. An exact empty stays empty.
    assert_view(&rt, "pilot", FEB_1, &old_at, &[]).await;
    assert_view(&rt, "pilot", FEB_1, &new_at, &["new"]).await;
    // Same recorded cutoff, different valid cutoff; the closed interval remains queryable.
    assert_view(&rt, "pilot", JAN_10, &new_at, &["old"]).await;
    assert_view(&rt, "other", FEB_1, &new_at, &[]).await;
    assert_view(&rt, "other", FEB_1, &other_at, &["other"]).await;
    assert_view(&rt, "pilot", FEB_1, &other_at, &["new"]).await;
    drop(rt);
    drop(store);
    let reopened = strict_runtime(open_store(&dir));
    assert_view(&reopened, "pilot", JAN_10, &other_at, &["old"]).await;
    assert_view(&reopened, "pilot", FEB_1, &other_at, &["new"]).await;
    assert_version_citations(&reopened, &old_at, &new_at).await;
}

/// The trusted artifact resolver is the fixture's explicit allowlist. The projected
/// handle is an opaque key, never a path or authority to fetch from the network.
async fn assert_version_citations(rt: &KnowledgeRuntime, old_at: &str, new_at: &str) {
    let scope = Scope::new("pilot");
    assert!(rt
        .query_evidence_refs_for_claim_as_of("claim-pilot", Some("new"), Some(&scope), old_at, 8)
        .await
        .expect("recorded cutoff on evidence handles")
        .is_empty());

    for (version, valid, recorded, artifact, range, quote, wrong_quote) in [
        (
            "old",
            JAN_10,
            old_at,
            "report: stable",
            8..14,
            "stable",
            "degraded",
        ),
        (
            "new",
            FEB_1,
            new_at,
            "result=degraded",
            7..15,
            "degraded",
            "stable",
        ),
    ] {
        assert_view(rt, "pilot", valid, recorded, &[version]).await;
        let handles = rt
            .query_evidence_refs_for_claim_as_of(
                "claim-pilot",
                Some(version),
                Some(&scope),
                recorded,
                8,
            )
            .await
            .expect("exact version's explicit historical evidence handles");
        let [handle] = handles.as_slice() else {
            panic!("expected exactly one version-bound handle");
        };
        let expected_handle = format!("fixture://pilot/{version}");
        assert_eq!(handle.fetch_handle, expected_handle);
        assert_eq!(
            handle.claim_version_id.as_ref().map(|id| id.as_str()),
            Some(version)
        );
        assert_eq!(handle.scope_key, scope.key());
        let bytes = artifact.as_bytes();
        let source = SourceVersionIdentity::new(&expected_handle, version);
        let item = EvidenceItem {
            id: version.into(),
            kind: EvidenceKind::FileChange,
            source: expected_handle.clone(),
            digest: sha256_bytes(bytes),
            summary: String::new(),
            exit_code: None,
            duration_ms: 0,
        };
        assert_eq!(
            verify_evidence_binding(&item, &source, bytes, range.clone(), wrong_quote),
            Err(BindingError::QuoteMismatch)
        );
        let binding = verify_evidence_binding(&item, &source, bytes, range, quote)
            .expect("resolved bytes and span match");
        let claim = AgentClaim {
            id: "claim-pilot".into(),
            text: QUERY.into(),
            normalized_predicate: "deployment_status".into(),
            source_quote: String::new(),
            source_location: None,
            status: ClaimStatus::NotChecked,
        };
        let bundle =
            bundle_for_claim_with_bindings(&claim, std::slice::from_ref(&item), &[binding]);
        assert_eq!(bundle.evidence_links.len(), 1);
        assert_eq!(bundle.evidence_links[0].quote, quote);
        assert!(bundle.omitted_evidence_refs.is_empty());
        assert!(
            !agent_evidence_workbench::adjudicator::adjudicate(&claim, &[item])
                .judgment
                .support_state
                .is_strong()
        );
        println!("verified fixture citation; no support admission: {version} at valid={valid}: {quote:?}");
    }
}

#[tokio::test]
async fn overlapping_preferred_correction_is_rejected_without_changing_history() {
    let dir = TempDir::new().expect("temporary local database directory");
    let store = open_store(&dir);
    store
        .import_projection_batch(&batch(
            "pilot",
            "old",
            "cedar deployment stable",
            (JAN_1, None),
            None,
        ))
        .await
        .expect("import original open claim");
    let error = store
        .import_projection_batch(&batch(
            "pilot",
            "overlap",
            "cedar deployment degraded",
            (JAN_15, None),
            Some("old"),
        ))
        .await
        .expect_err("owner must reject an overlapping preferred interval");
    assert!(
        matches!(error, MemoryError::ImportInvalid { reason } if reason.contains("preferred-open claim interval conflict"))
    );
    let receipts = store
        .query_projection_imports(Some("pilot"), 10)
        .await
        .expect("read both success and failure log entries");
    let accepted = receipts
        .iter()
        .find(|row| row.source_envelope_id == "env-old")
        .expect("accepted original is logged");
    assert_eq!(accepted.status, "complete");
    let rejected = receipts
        .iter()
        .find(|row| row.source_envelope_id == "env-overlap")
        .expect("rejection is logged without importing claim content");
    assert_eq!(rejected.status, "failed");
    let after_attempt = chrono::Utc::now().to_rfc3339();
    drop(store);
    let rt = strict_runtime(open_store(&dir));
    assert_view(&rt, "pilot", FEB_1, &after_attempt, &["old"]).await;
}
