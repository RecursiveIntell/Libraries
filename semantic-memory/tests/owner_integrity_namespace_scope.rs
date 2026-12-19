#![allow(deprecated)]

use rusqlite::Connection;
use semantic_memory::compat::compat_trace_id::TraceId;
use semantic_memory::compat::legacy_import_envelope::{ImportEnvelope, ImportRecord};
use semantic_memory::{MemoryConfig, MemoryStore, MockEmbedder};
use stack_ids::EnvelopeId;
use tempfile::TempDir;

fn test_store() -> (MemoryStore, TempDir) {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::open_with_embedder(
        MemoryConfig {
            base_dir: dir.path().to_path_buf(),
            ..Default::default()
        },
        Box::new(MockEmbedder::new(768)),
    )
    .unwrap();
    (store, dir)
}

#[tokio::test]
async fn imported_namespace_reads_ignore_unrelated_legacy_graph_branch() {
    let (store, _dir) = test_store();
    let imported = ImportEnvelope {
        envelope_id: EnvelopeId::new("owner-integrity-import"),
        schema_version: "test-v1".into(),
        content_digest: "digest-owner-integrity-import".into(),
        source_authority: "test".into(),
        trace_id: Some(TraceId::new("trace-owner-integrity")),
        namespace: "tool-receipts".into(),
        records: vec![ImportRecord::Fact {
            content: "imported receipt fact".into(),
            source: Some("fixture".into()),
            metadata: Some(serde_json::json!({"test": true})),
        }],
    };
    store.import_envelope(&imported).await.unwrap();

    // A malformed graph projection in another namespace must not invalidate
    // unrelated reads; graph_edges are not the authority-lineage owner.
    let parent = store
        .add_fact("ops", "legacy parent", None, None)
        .await
        .unwrap();
    let child_a = store
        .add_fact("ops", "legacy child a", None, None)
        .await
        .unwrap();
    let child_b = store
        .add_fact("ops", "legacy child b", None, None)
        .await
        .unwrap();
    for child in [&child_a, &child_b] {
        store
            .add_graph_edge(
                &format!("fact:{child}"),
                &format!("fact:{parent}"),
                semantic_memory::GraphEdgeType::Entity {
                    relation: "supersedes".into(),
                },
                1.0,
                None,
            )
            .await
            .unwrap();
    }

    let lineage = store
        .authority()
        .append(
            semantic_memory::AuthorityPermit::operator_system(
                "principal:owner-integrity",
                "owner-integrity-test",
                semantic_memory::AuthorityPermit::APPEND_CAPABILITY,
            ),
            "owner-integrity-lineage-append".into(),
            "tool-receipts".into(),
            "lineage version one".into(),
            None,
        )
        .await
        .unwrap();
    store
        .authority()
        .supersede(
            semantic_memory::AuthorityPermit::operator_system(
                "principal:owner-integrity",
                "owner-integrity-test",
                semantic_memory::AuthorityPermit::SUPERSEDE_CAPABILITY,
            ),
            "owner-integrity-lineage-supersede".into(),
            lineage.affected_ids[0].clone(),
            "lineage version two".into(),
            None,
        )
        .await
        .unwrap();

    let facts = store.list_facts("tool-receipts", 10, 0).await.unwrap();
    assert_eq!(facts.len(), 2);
    assert!(
        facts
            .iter()
            .any(|fact| fact.content == "imported receipt fact")
    );
    assert!(
        facts
            .iter()
            .any(|fact| fact.content == "lineage version two")
    );
    // The projection has two candidate successors, but this does not falsify
    // canonical authority state: neither legacy graph edge owns a lineage.
    let ops = store.list_facts("ops", 10, 0).await.unwrap();
    assert_eq!(ops.len(), 2);
    assert!(ops.iter().any(|fact| fact.content == "legacy child a"));
    assert!(ops.iter().any(|fact| fact.content == "legacy child b"));

    // Prove the guard still rejects corruption in its canonical owner tables.
    let owner_fact_id = facts
        .iter()
        .find(|fact| fact.content == "imported receipt fact")
        .unwrap()
        .id
        .clone();
    let conn = Connection::open(_dir.path().join("memory.db")).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    let lineage_id: String = conn
        .query_row(
            "SELECT lineage_id FROM authority_lineages LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE authority_lineages SET active_head_id = ?1 WHERE lineage_id = ?2",
        rusqlite::params![owner_fact_id, lineage_id],
    )
    .unwrap();
    assert!(store.list_facts("tool-receipts", 10, 0).await.is_err());
}
