//! A question gets the stored answer: also right after a write, when a fact was
//! corrected, when the answer is in a document, and for imported claims.

use semantic_memory::{
    GraphEdgeType, MemoryConfig, MemoryStore, MockEmbedder, ProjectionQuery, Role, SearchResult,
    SearchSource, SearchSourceType, StateView,
};
use std::sync::Arc;

fn open(dir: &std::path::Path) -> MemoryStore {
    let mut config = MemoryConfig {
        base_dir: dir.to_path_buf(),
        ..Default::default()
    };
    config.embedding.dimensions = 64;
    // The mock's vectors are random, so nothing is too far away.
    config.search.min_similarity = -1.0;
    MemoryStore::open_with_embedder(config, Box::new(MockEmbedder::new(64))).unwrap()
}

fn has(results: &[SearchResult], text: &str) -> bool {
    results.iter().any(|r| r.content.contains(text))
}

async fn ask(store: &MemoryStore, question: &str) -> Vec<SearchResult> {
    store.search(question, Some(5), None, None).await.unwrap()
}

// ─── A repeated question after a write ──────────────────────────

#[tokio::test]
async fn a_second_process_sees_new_facts() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (open(dir.path()), open(dir.path()));
    a.add_fact("general", "the release plan is a draft", None, None)
        .await
        .unwrap();
    ask(&a, "release plan").await;
    b.add_fact("general", "the release plan moved to March", None, None)
        .await
        .unwrap();
    assert!(has(&ask(&b, "release plan").await, "March"));
    assert!(has(&ask(&a, "release plan").await, "March"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_during_a_write_does_not_freeze_the_old_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(dir.path()));
    let mut missing = 0;
    for i in 0..100 {
        let question = format!("topic{i}");
        let (searcher, asked) = (store.clone(), question.clone());
        let search = tokio::spawn(async move {
            for _ in 0..3 {
                ask(&searcher, &asked).await;
            }
        });
        store
            .add_fact("general", &format!("{question} was decided"), None, None)
            .await
            .unwrap();
        search.await.unwrap();
        if !has(&ask(&store, &question).await, "was decided") {
            missing += 1;
        }
    }
    assert_eq!(missing, 0, "{missing} of 100 facts can't be found");
}

#[tokio::test]
async fn saved_and_deleted_documents_change_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    assert!(ask(&store, "deploy steps").await.is_empty());
    let id = store
        .ingest_document(
            "Ops",
            "The deploy steps are build, test, ship.",
            "proj",
            None,
            None,
        )
        .await
        .unwrap();
    assert!(has(&ask(&store, "deploy steps").await, "ship"));
    store.delete_document(&id).await.unwrap();
    assert!(!has(&ask(&store, "deploy steps").await, "ship"));
}

#[tokio::test]
async fn a_read_only_store_sees_what_the_writer_adds() {
    let dir = tempfile::tempdir().unwrap();
    let writer = open(dir.path());
    let mut config = MemoryConfig {
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    config.embedding.dimensions = 64;
    let reader =
        MemoryStore::open_existing_read_only_with_embedder(config, Box::new(MockEmbedder::new(64)))
            .unwrap();
    assert!(ask(&reader, "garage code").await.is_empty());
    writer
        .add_fact("general", "the garage code changed", None, None)
        .await
        .unwrap();
    assert!(has(&ask(&reader, "garage code").await, "changed"));
}

// ─── Facts and documents in one order ───────────────────────────

#[tokio::test]
async fn the_document_that_answers_comes_before_facts_that_share_one_word() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    for i in 0..12 {
        store
            .add_fact(
                "general",
                &format!("note {i}: the server was restarted on day {i}"),
                None,
                None,
            )
            .await
            .unwrap();
    }
    store
        .ingest_document(
            "Runbook",
            "Zebrafish migration: move the zebrafish server before the migration window.",
            "general",
            None,
            None,
        )
        .await
        .unwrap();
    let found = store
        .search_fts_only("zebrafish server migration", Some(5), None, None)
        .await
        .unwrap();
    assert!(has(&found[..1], "Zebrafish"), "{found:?}");
    assert_eq!(found.len(), 5);
    assert_eq!(found[0].bm25_rank, Some(1));
}

#[tokio::test]
async fn words_order_hits_of_every_kind_by_what_they_match() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let chat = store.create_session("chat").await.unwrap();
    // Common words alone must not beat the rare word that was asked for.
    store
        .ingest_document(
            "Intro",
            "What is the plan for the day, and what is the plan for the week?",
            "general",
            None,
            None,
        )
        .await
        .unwrap();
    for i in 0..8 {
        store
            .add_fact(
                "general",
                &format!("what the plan for room {i} is"),
                None,
                None,
            )
            .await
            .unwrap();
    }
    store
        .add_fact(
            "general",
            "the quokka enclosure opens in spring",
            None,
            None,
        )
        .await
        .unwrap();
    store
        .add_message_embedded(
            &chat,
            Role::User,
            "what is the plan for the quokka enclosure?",
            None,
            None,
        )
        .await
        .unwrap();
    let kinds = [
        SearchSourceType::Facts,
        SearchSourceType::Chunks,
        SearchSourceType::Messages,
    ];
    let found = store
        .search_fts_only(
            "what is the plan for the quokka enclosure",
            Some(12),
            None,
            Some(&kinds),
        )
        .await
        .unwrap();
    let order: Vec<&str> = found.iter().map(|r| r.content.as_str()).collect();
    assert_eq!(order[0], "what is the plan for the quokka enclosure?");
    assert_eq!(
        order[1], "the quokka enclosure opens in spring",
        "{order:?}"
    );
    assert!(order[2].starts_with("What is the plan for the day"));
    assert_eq!(found.len(), 11);
}

#[tokio::test]
async fn facts_alone_keep_their_own_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    for text in [
        "the harbour office closes at five",
        "harbour harbour harbour: the harbour office",
        "an office",
    ] {
        store.add_fact("general", text, None, None).await.unwrap();
    }
    let alone = store
        .search_fts_only("harbour office", Some(5), None, None)
        .await
        .unwrap();
    store
        .ingest_document("Cooking", "Boil the office eggs.", "general", None, None)
        .await
        .unwrap();
    let with_document = store
        .search_fts_only("harbour office", Some(5), None, None)
        .await
        .unwrap();
    let facts = |results: &[SearchResult]| -> Vec<String> {
        results
            .iter()
            .filter(|r| matches!(r.source, SearchSource::Fact { .. }))
            .map(|r| r.content.clone())
            .collect()
    };
    assert_eq!(facts(&alone).len(), 3);
    assert_eq!(facts(&alone), facts(&with_document));
}

// ─── Corrected facts ────────────────────────────────────────────

/// The same fact, corrected until `versions` versions exist.
async fn corrected_fact(store: &MemoryStore, versions: usize) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for version in 1..=versions {
        let id = store
            .add_fact(
                "general",
                &format!("the backup server address is 10.0.0.{version}"),
                None,
                None,
            )
            .await
            .unwrap();
        if let Some(old) = ids.last() {
            let relation = GraphEdgeType::Entity {
                relation: "supersedes".into(),
            };
            store
                .add_graph_edge(
                    &format!("fact:{id}"),
                    &format!("fact:{old}"),
                    relation,
                    1.0,
                    None,
                )
                .await
                .unwrap();
        }
        ids.push(id);
    }
    ids
}

#[tokio::test]
async fn the_current_version_is_found_after_many_corrections() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    // More versions than the candidate pool holds (50).
    corrected_fact(&store, 70).await;
    store
        .add_fact("general", "the backup server is in the attic", None, None)
        .await
        .unwrap();
    let question = "backup server address";
    let by_words = store
        .search_fts_only(question, Some(5), None, None)
        .await
        .unwrap();
    let by_meaning = store
        .search_vector_only(question, Some(5), None, None)
        .await
        .unwrap();
    let explained: Vec<SearchResult> = store
        .search_explained(question, Some(5), None, None)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.result)
        .collect();
    for (way, found) in [
        ("words", by_words),
        ("meaning", by_meaning),
        ("both", ask(&store, question).await),
        ("explained", explained),
    ] {
        assert!(has(&found, "10.0.0.70"), "{way}: {found:?}");
        assert!(has(&found, "attic"), "{way}: {found:?}");
        assert_eq!(found.len(), 2, "{way}: old versions in {found:?}");
    }
}

#[tokio::test]
async fn old_versions_stay_available_to_the_views_that_ask_for_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    corrected_fact(&store, 8).await;
    let found = store
        .search_with_view(
            "backup server address",
            Some(20),
            None,
            None,
            StateView::IncludeSuperseded,
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 8);
}

// ─── Changed documents ──────────────────────────────────────────

#[tokio::test]
async fn a_changed_document_replaces_its_old_text() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let save = |text: &'static str| {
        store.ingest_document("README", text, "proj", Some("/a/README.md"), None)
    };
    let first = save("Port is 8080.").await.unwrap();
    assert_eq!(save("Port is 8080.").await.unwrap(), first);
    let second = save("Port is 9090 since March.").await.unwrap();

    let found = ask(&store, "Port").await;
    assert!(has(&found, "9090"), "the new text was dropped: {found:?}");
    assert!(!has(&found, "8080"), "the old text is still found");
    // Whoever kept the id can still list, count and delete the document.
    assert_eq!(second, first);
    assert_eq!(store.list_documents("proj", 10, 0).await.unwrap().len(), 1);
    store.delete_document(&first).await.unwrap();
    assert!(ask(&store, "Port").await.is_empty());
}

#[tokio::test]
async fn documents_that_only_share_a_title_are_all_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    for (text, path) in [
        ("The kitchen is blue.", Some("/a/README.md")),
        ("The garage is green.", Some("/b/README.md")),
        ("The attic is white.", None),
        // Without a path nobody can tell an edit from another document.
        ("The cellar is grey.", None),
        ("The cellar is grey.", None),
    ] {
        store
            .ingest_document("README", text, "proj", path, None)
            .await
            .unwrap();
    }
    assert_eq!(store.list_documents("proj", 10, 0).await.unwrap().len(), 4);
    for (question, answer) in [
        ("kitchen", "blue"),
        ("garage", "green"),
        ("attic", "white"),
        ("cellar", "grey"),
    ] {
        assert!(has(&ask(&store, question).await, answer), "{question}");
    }
}

// ─── Imported claims ────────────────────────────────────────────

fn claim(n: usize, content: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "claim_version", "claim_version_id": format!("v{n}"), "claim_id": format!("c{n}"),
        "claim_state": "active", "projection_family": "forge_verification",
        "subject_entity_id": "ent", "predicate": "build_state", "object_anchor": "\"x\"",
        "recorded_at": "2026-01-01T00:00:00Z", "freshness": "current", "preferred_open": true,
        "contradiction_status": "none", "content": content, "confidence": 0.9
    })
}

async fn import(store: &MemoryStore, n: usize, records: Vec<serde_json::Value>) {
    try_import(store, n, records).await.unwrap();
}

async fn try_import(
    store: &MemoryStore,
    n: usize,
    records: Vec<serde_json::Value>,
) -> Result<(), semantic_memory::MemoryError> {
    let batch = serde_json::json!({
        "source_envelope_id": format!("env-{n}"), "schema_version": "export_envelope_v1",
        "content_digest": format!("{n:064x}"), "source_authority": "forge",
        "scope_key": {"namespace": "test"}, "trace_ctx": {"trace_id": format!("trace-{n}")},
        "source_exported_at": "2026-01-01T00:00:00Z", "transformed_at": "2026-01-01T00:00:01Z",
        "records": records
    });
    store
        .import_projection_batch_json_compat(&batch.to_string())
        .await
        .map(|_| ())
}

fn query() -> ProjectionQuery {
    ProjectionQuery::new(stack_ids::ScopeKey::namespace_only("test"))
}

async fn claims(store: &MemoryStore, query: ProjectionQuery) -> Vec<String> {
    let rows = store.query_claim_versions(query).await.unwrap();
    rows.into_iter().map(|row| row.content).collect()
}

#[tokio::test]
async fn an_older_claim_is_found_by_its_words() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    import(&store, 1, vec![claim(0, "the zebrafish build is red")]).await;
    let many = (1..=400).map(|i| claim(i, "ordinary build")).collect();
    import(&store, 2, many).await;
    let mut by_word = query();
    by_word.text_query = Some("is the Zebrafish red?".into());
    by_word.limit = 5;
    assert_eq!(
        claims(&store, by_word.clone()).await,
        ["the zebrafish build is red"]
    );
    by_word.text_query = Some("zebrafish build".into());
    let found = claims(&store, by_word).await;
    assert_eq!(found.len(), 5);
    assert_eq!(found[0], "the zebrafish build is red");
}

#[tokio::test]
async fn common_words_alone_do_not_match_a_claim() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    import(&store, 1, vec![claim(1, "the build is green")]).await;
    let mut asked = query();
    asked.limit = 5;
    asked.text_query = Some("what is the weather?".into());
    assert!(claims(&store, asked.clone()).await.is_empty());
    // A search for nothing but such words still means them.
    asked.text_query = Some("is the".into());
    assert_eq!(claims(&store, asked).await.len(), 1);
}

#[tokio::test]
async fn an_older_name_is_found_among_many() {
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
    let many = (1..=300).map(|n| alias(n, &format!("other {n}"))).collect();
    import(&store, 2, many).await;
    let mut by_name = query();
    by_name.text_query = Some("quokka".into());
    by_name.limit = 5;
    let found = store.query_entity_aliases(by_name).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].alias_text, "Quokka");
}

#[tokio::test]
async fn times_are_compared_as_times() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    // 23:30 UTC on the 1st, written with the offset of its author.
    let mut row = claim(1, "the window is open");
    row["valid_from"] = "2026-01-02T01:30:00+02:00".into();
    row["valid_to"] = "2026-01-02T03:30:00+02:00".into();
    import(&store, 1, vec![row]).await;
    for (at, known) in [
        ("2026-01-01T23:00:00Z", false),
        ("2026-01-01T23:45:00Z", true),
        ("2026-01-01T18:45:00-05:00", true),
        ("2026-01-02T01:45:00Z", false),
    ] {
        let mut then = query();
        then.valid_at = Some(at.into());
        assert_eq!(!claims(&store, then).await.is_empty(), known, "{at}");
    }
    let recorded = chrono::Utc::now() + chrono::Duration::seconds(5);
    let elsewhere = recorded.with_timezone(&chrono::FixedOffset::west_opt(9 * 3600).unwrap());
    let mut by_then = query();
    by_then.recorded_at_or_before = Some(elsewhere.to_rfc3339());
    assert_eq!(claims(&store, by_then).await.len(), 1);
}

fn version(n: usize, content: &str, from: &str, replaces: Option<&str>) -> serde_json::Value {
    let mut row = claim(n, content);
    row["claim_id"] = "c1".into();
    row["valid_from"] = from.into();
    if let Some(old) = replaces {
        row["supersedes_claim_version_id"] = old.into();
    }
    row
}

#[tokio::test]
async fn a_newer_version_of_a_claim_closes_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    import(
        &store,
        1,
        vec![version(1, "build is red", "2026-01-01T00:00:00Z", None)],
    )
    .await;
    let before = chrono::Utc::now().to_rfc3339();
    let second = version(2, "build is green", "2026-01-03T00:00:00Z", Some("v1"));
    import(&store, 2, vec![second]).await;
    let third = version(3, "build is blue", "2026-01-05T00:00:00Z", Some("v2"));
    import(&store, 3, vec![third]).await;

    let rows = store.query_claim_versions(query()).await.unwrap();
    assert_eq!(rows[0].content, "build is blue");
    assert_eq!(rows.iter().filter(|r| r.preferred_open).count(), 1);
    for (at, answer) in [
        ("2026-01-02T00:00:00Z", "build is red"),
        ("2026-01-04T00:00:00Z", "build is green"),
        ("2026-01-06T00:00:00Z", "build is blue"),
    ] {
        let mut then = query();
        then.valid_at = Some(at.into());
        assert_eq!(claims(&store, then).await, [answer], "{at}");
    }
    // What was known before version 2 arrived: version 1, with no end.
    let mut known_then = query();
    known_then.valid_at = Some("2026-01-06T00:00:00Z".into());
    known_then.recorded_at_or_before = Some(before);
    let rows = store.query_claim_versions(known_then).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content, "build is red");
    assert!(rows[0].preferred_open && rows[0].valid_to.is_none());
}

#[tokio::test]
async fn versions_in_one_batch_follow_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    import(
        &store,
        1,
        vec![
            version(2, "build is green", "2026-01-03T00:00:00Z", Some("v1")),
            version(1, "build is red", "2026-01-01T00:00:00Z", None),
        ],
    )
    .await;
    let rows = store.query_claim_versions(query()).await.unwrap();
    assert_eq!(rows[0].content, "build is green");
    assert_eq!(rows[1].valid_to.as_deref(), Some("2026-01-03T00:00:00Z"));
    assert!(!rows[1].preferred_open);
}

#[tokio::test]
async fn versions_that_only_overlap_are_still_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let first = version(1, "build is red", "2026-01-03T00:00:00Z", None);
    import(&store, 1, vec![first]).await;
    let mut other_claim = version(2, "build is blue", "2026-01-04T00:00:00Z", Some("v1"));
    other_claim["claim_id"] = "c2".into();
    import(&store, 2, vec![other_claim]).await;
    for (n, row) in [
        // Names nothing it replaces.
        version(3, "build is green", "2026-01-04T00:00:00Z", None),
        // Names it, but starts earlier.
        version(4, "build is green", "2026-01-02T00:00:00Z", Some("v1")),
    ]
    .into_iter()
    .enumerate()
    {
        try_import(&store, 10 + n, vec![row]).await.unwrap_err();
    }
    let mut first_claim = query();
    first_claim.claim_id = Some(stack_ids::ClaimId::new("c1"));
    let rows = store.query_claim_versions(first_claim).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].preferred_open && rows[0].valid_to.is_none());
}

#[tokio::test]
async fn a_newer_version_of_a_relation_closes_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let relation = |n: usize, from: &str, replaces: Option<&str>| {
        serde_json::json!({
            "kind": "relation_version", "relation_version_id": format!("r{n}"),
            "subject_entity_id": "ent", "predicate": "runs_on", "object_anchor": "\"atlas\"",
            "scope_key": {"namespace": "test"}, "valid_from": from,
            "recorded_at": from, "preferred_open": true,
            "supersedes_relation_version_id": replaces, "contradiction_status": "none",
            "source_confidence": 0.5, "projection_family": "forge_verification",
            "freshness": "current"
        })
    };
    import(&store, 1, vec![relation(1, "2026-01-01T00:00:00Z", None)]).await;
    import(
        &store,
        2,
        vec![relation(2, "2026-01-03T00:00:00Z", Some("r1"))],
    )
    .await;
    let rows = store.query_relation_versions(query()).await.unwrap();
    assert_eq!(rows[0].relation_version_id.as_str(), "r2");
    assert_eq!(rows.iter().filter(|r| r.preferred_open).count(), 1);
    assert_eq!(rows[1].valid_to.as_deref(), Some("2026-01-03T00:00:00Z"));
}
