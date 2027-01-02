#![allow(clippy::expect_used)]

//! Once claims are imported into a namespace, ordinary questions must still
//! find the facts and documents that answer them.

use knowledge_runtime::{
    adapters::semantic_memory::SemanticMemoryAdapter, KnowledgeRuntime, RuntimeConfig, Scope,
};
use semantic_memory::{MemoryConfig, MemoryStore, MockEmbedder};

fn open(dir: &std::path::Path) -> MemoryStore {
    let mut config = MemoryConfig {
        base_dir: dir.to_path_buf(),
        ..Default::default()
    };
    config.embedding.dimensions = 64;
    MemoryStore::open_with_embedder(config, Box::new(MockEmbedder::new(64))).unwrap()
}

async fn import(store: &MemoryStore, n: usize, records: Vec<serde_json::Value>) {
    let batch = serde_json::json!({
        "source_envelope_id": format!("env-{n}"), "schema_version": "export_envelope_v1",
        "content_digest": format!("{n:064x}"), "source_authority": "forge",
        "scope_key": {"namespace": "test"}, "trace_ctx": {"trace_id": format!("t{n}")},
        "source_exported_at": "2026-01-01T00:00:00Z", "transformed_at": "2026-01-01T00:00:01Z",
        "records": records
    });
    store
        .import_projection_batch_json_compat(&batch.to_string())
        .await
        .unwrap();
}

fn claim(n: usize, content: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "claim_version", "claim_version_id": format!("v{n}"), "claim_id": format!("c{n}"),
        "claim_state": "active", "projection_family": "forge_verification",
        "subject_entity_id": "ent", "predicate": "build_state", "object_anchor": "\"x\"",
        "recorded_at": "2026-01-01T00:00:00Z", "freshness": "current", "preferred_open": true,
        "contradiction_status": "none", "content": content, "confidence": 0.9
    })
}

fn runtime(store: MemoryStore, strict_temporal: bool) -> KnowledgeRuntime {
    let config = RuntimeConfig {
        default_scope: Scope::new("test"),
        query: Default::default(),
        entity: Default::default(),
        projection: Default::default(),
        strict_temporal,
        strict_scope: false,
    };
    KnowledgeRuntime::new(config, SemanticMemoryAdapter::new(store)).unwrap()
}

async fn ask(store: &MemoryStore, question: &str) -> Vec<String> {
    let (results, _) = runtime(store.clone(), false)
        .query(question, None)
        .await
        .unwrap();
    results.into_iter().map(|r| r.content).collect()
}

fn has(found: &[String], text: &str) -> bool {
    found.iter().any(|content| content.contains(text))
}

#[tokio::test]
async fn asking_for_the_latest_still_finds_the_fact() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store
        .add_fact("test", "the kitchen remodel starts in May", None, None)
        .await
        .unwrap();
    import(&store, 1, vec![claim(7, "build 7 is green")]).await;
    for question in [
        "kitchen remodel",
        "what is the latest on the kitchen remodel?",
        "did the kitchen remodel change this week",
        "what was decided about the kitchen remodel last month",
        "what happened with the kitchen remodel since spring",
    ] {
        let found = ask(&store, question).await;
        assert!(has(&found, "kitchen"), "{question}: {found:?}");
    }
}

#[tokio::test]
async fn claims_that_share_a_small_word_do_not_push_the_fact_out() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store
        .add_fact("test", "the kitchen remodel starts in May", None, None)
        .await
        .unwrap();
    let builds = (0..20).map(|n| claim(n, &format!("the build {n} is green")));
    import(&store, 1, builds.collect()).await;
    let found = ask(&store, "when does the kitchen remodel start").await;
    assert_eq!(found, ["the kitchen remodel starts in May"]);
}

#[tokio::test]
async fn many_matching_claims_leave_room_for_memories() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    for text in [
        "the kitchen remodel starts in May",
        "the kitchen tiles are ordered",
    ] {
        store.add_fact("test", text, None, None).await.unwrap();
    }
    let claims = (0..30).map(|n| claim(n, &format!("kitchen check {n} passed")));
    import(&store, 1, claims.collect()).await;
    let found = ask(&store, "kitchen remodel tiles").await;
    assert_eq!(found.len(), 10);
    assert!(
        has(&found[..4], "remodel") && has(&found[..4], "tiles"),
        "{found:?}"
    );
    assert!(has(&found[..4], "check"), "{found:?}");
}

#[tokio::test]
async fn this_week_includes_what_was_saved_this_week() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    import(&store, 1, vec![claim(7, "build 7 is green")]).await;
    for question in ["which build passed this week", "build this month"] {
        let found = ask(&store, question).await;
        assert!(has(&found, "build 7"), "{question}: {found:?}");
    }
    // Nothing was known yet by the end of last week.
    let found = ask(&store, "which build passed last month").await;
    assert!(!has(&found, "build 7"), "{found:?}");
}

#[tokio::test]
async fn strict_time_questions_are_answered_from_claims_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store
        .add_fact("test", "the build machine is loud", None, None)
        .await
        .unwrap();
    import(&store, 1, vec![claim(7, "build 7 is green")]).await;
    let (results, _) = runtime(store, true)
        .query("which build passed this week", None)
        .await
        .unwrap();
    let found: Vec<_> = results.into_iter().map(|r| r.content).collect();
    assert_eq!(found, ["build 7 is green"]);
}

#[tokio::test]
async fn a_known_name_resolves_however_many_newer_ones_there_are() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let alias = |n: usize, text: &str| {
        serde_json::json!({
            "kind": "entity_alias", "canonical_entity_id": format!("ent-{n}"), "alias_text": text,
            "alias_source": "forge", "confidence": 0.9, "merge_decision": "pending_review",
            "scope": {"namespace": "test"}, "review_state": "unreviewed",
            "is_human_confirmed": false, "is_human_confirmed_final": false
        })
    };
    import(&store, 1, vec![alias(0, "Quokka")]).await;
    let newer = (1..=100).map(|n| alias(n, &format!("Wombat {n}")));
    import(&store, 2, newer.collect()).await;
    let adapter = SemanticMemoryAdapter::new(store);
    let scope = Scope::new("test");
    for (name, id) in [("quokka", "ent-0"), ("Wombat 73", "ent-73")] {
        let found = adapter
            .query_alias_candidates(name, &scope, 4)
            .await
            .unwrap();
        assert_eq!(found[0].canonical_entity_id.as_str(), id, "{name}");
    }
    // A slip of the finger is still forgiven.
    let found = adapter
        .query_alias_candidates("Wombt 9", &scope, 4)
        .await
        .unwrap();
    assert!(found.iter().any(|alias| alias.alias_text == "Wombat 9"));
}
