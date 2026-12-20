//! Durable memory witnesses (RED first). Assert hit identity and count, never exit status.

use aidens_memory_kit::durable::{
    validate_durable_root, DurableMemoryError, DurableMemoryStore, EmbedderChoiceV1,
};
use std::path::PathBuf;

fn unique_canary(label: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("CANARY-{label}-{}-{nanos}", std::process::id())
}

fn temp_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "aidens-durable-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ))
}

fn mock() -> EmbedderChoiceV1 {
    EmbedderChoiceV1::MockDeterministicNotSemantic { dimensions: 768 }
}

// ---- canonical-DB refusal -------------------------------------------------

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME"))
}

#[test]
fn refuses_canonical_ares_store_root_exactly() {
    let err = validate_durable_root(&home().join(".ares").join("semantic-memory.db"))
        .expect_err("canonical ares root must be refused");
    assert!(matches!(err, DurableMemoryError::Refused { .. }), "{err:?}");
}

#[test]
fn refuses_canonical_hermes_store_root_and_child() {
    let hermes = home().join(".hermes").join("semantic-memory.db");
    assert!(matches!(
        validate_durable_root(&hermes),
        Err(DurableMemoryError::Refused { .. })
    ));
    // Not-yet-existing child of the canonical root must also be refused.
    assert!(matches!(
        validate_durable_root(&hermes.join("nested").join("new")),
        Err(DurableMemoryError::Refused { .. })
    ));
}

#[test]
fn refuses_symlink_pointing_at_canonical_root() {
    let tmp = temp_root("symlink");
    std::fs::create_dir_all(&tmp).expect("mkdir");
    let link = tmp.join("alias");
    std::os::unix::fs::symlink(home().join(".ares").join("semantic-memory.db"), &link)
        .expect("symlink");
    let result = validate_durable_root(&link);
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(
        matches!(result, Err(DurableMemoryError::Refused { .. })),
        "symlink to canonical root must be refused, got {result:?}"
    );
}

/// The canonical store may not exist yet. A link made before it is created
/// must still be refused, or the store would later be opened through it.
#[test]
fn refuses_chained_and_relative_symlinks_to_canonical_root() {
    let tmp = temp_root("symlink-chain");
    std::fs::create_dir_all(tmp.join("inner")).expect("mkdir");
    let canonical = home().join(".ares").join("semantic-memory.db");
    // alias -> inner/hop (relative) -> canonical (absolute), plus a child and `..`.
    std::os::unix::fs::symlink(&canonical, tmp.join("inner").join("hop")).expect("symlink hop");
    std::os::unix::fs::symlink("inner/hop", tmp.join("alias")).expect("symlink alias");
    let cases = [
        tmp.join("alias"),
        tmp.join("alias").join("nested").join("new"),
        tmp.join("inner").join("..").join("alias"),
    ];
    let results: Vec<_> = cases
        .iter()
        .map(|path| validate_durable_root(path))
        .collect();
    let _ = std::fs::remove_dir_all(&tmp);
    for (path, result) in cases.iter().zip(results) {
        assert!(
            matches!(result, Err(DurableMemoryError::Refused { .. })),
            "{} must be refused, got {result:?}",
            path.display()
        );
    }
}

#[test]
fn symlink_loop_is_an_error_not_an_accepted_root() {
    let tmp = temp_root("symlink-loop");
    std::fs::create_dir_all(&tmp).expect("mkdir");
    std::os::unix::fs::symlink(tmp.join("b"), tmp.join("a")).expect("symlink a");
    std::os::unix::fs::symlink(tmp.join("a"), tmp.join("b")).expect("symlink b");
    let result = validate_durable_root(&tmp.join("a"));
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(
        result.is_err(),
        "a symlink loop must not be accepted: {result:?}"
    );
}

/// A link to an ordinary directory is still an ordinary root.
#[test]
fn accepts_symlink_to_an_ordinary_root() {
    let tmp = temp_root("symlink-ok");
    std::fs::create_dir_all(tmp.join("real")).expect("mkdir");
    std::os::unix::fs::symlink(tmp.join("real"), tmp.join("alias")).expect("symlink");
    let result = validate_durable_root(&tmp.join("alias"));
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn accepts_ordinary_aidens_owned_root() {
    let root = temp_root("accept");
    let accepted = validate_durable_root(&root).expect("ordinary root accepted");
    assert_eq!(accepted, root);
    let _ = std::fs::remove_dir_all(&root);
}

// ---- add / search / namespace isolation ---------------------------------

#[tokio::test]
async fn add_then_search_returns_canary_in_same_namespace() {
    let root = temp_root("roundtrip");
    let store = DurableMemoryStore::open(&root, mock()).expect("open durable");
    let canary = unique_canary("A");
    let id = store
        .add_fact("canary-A", &format!("note {canary}"), Some("test"))
        .await
        .expect("add");
    let hits = store.search("canary-A", &canary, 5).await.expect("search");
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(hits.len(), 1, "exactly one hit expected, got {hits:?}");
    assert_eq!(hits[0].fact_id, id);
    assert_eq!(hits[0].namespace, "canary-A");
}

#[tokio::test]
async fn namespace_isolation_other_namespace_returns_zero_hits() {
    let root = temp_root("isolation");
    let store = DurableMemoryStore::open(&root, mock()).expect("open durable");
    let canary = unique_canary("iso");
    store
        .add_fact("canary-A", &format!("note {canary}"), None)
        .await
        .expect("add A");
    let in_b = store
        .search("canary-B", &canary, 5)
        .await
        .expect("search B");
    let in_a = store
        .search("canary-A", &canary, 5)
        .await
        .expect("search A");
    let _ = std::fs::remove_dir_all(&root);
    assert!(in_b.is_empty(), "namespace leak: {in_b:?}");
    assert_eq!(in_a.len(), 1, "positive control must hit");
}

// ---- restart persistence -------------------------------------------------

#[tokio::test]
async fn restart_persistence_second_open_finds_same_fact_id() {
    let root = temp_root("restart");
    let canary = unique_canary("restart");
    let id = {
        let store = DurableMemoryStore::open(&root, mock()).expect("open 1");
        store
            .add_fact("canary-R", &format!("note {canary}"), None)
            .await
            .expect("add")
    };
    // New store handle = new open of the same durable root (process-restart analogue).
    let reopened = DurableMemoryStore::open(&root, mock()).expect("open 2");
    let hits = reopened
        .search("canary-R", &canary, 5)
        .await
        .expect("search");
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(hits.len(), 1, "persistence lost: {hits:?}");
    assert_eq!(hits[0].fact_id, id);
}

// ---- as-of: owner temporal leg reads projections, not plain facts --------

#[tokio::test]
async fn as_of_over_plain_add_fact_is_measured_empty_and_not_faked() {
    let root = temp_root("asof-plain");
    let store = DurableMemoryStore::open(&root, mock()).expect("open durable");
    let canary = unique_canary("asof");
    store
        .add_fact("canary-T", &format!("note {canary}"), None)
        .await
        .expect("add");
    let out = store
        .as_of(
            "canary-T",
            &canary,
            "2026-12-19T00:00:00Z",
            "2026-12-19T23:59:59Z",
        )
        .await
        .expect("as_of call must succeed (typed result), not error");
    let _ = std::fs::remove_dir_all(&root);
    // Measured owner behavior (2026-12-19, owner knowledge-runtime query_temporal):
    // the plain fact IS returned, but the result is explicitly degraded with
    // `temporal-downgrade` + `query-degraded`. The witness asserts that contract:
    // the hit must be present AND the degradation must be disclosed. It must not
    // present a plain fact as an exact valid-time answer.
    assert_eq!(
        out.result_count, 1,
        "plain fact should be returned: {out:?}"
    );
    assert!(
        out.degraded,
        "as-of over a plain fact must be disclosed degraded: {out:?}"
    );
    assert!(
        out.degradation.iter().any(|d| d == "temporal-downgrade"),
        "temporal-downgrade must be disclosed: {out:?}"
    );
    assert_eq!(out.valid_at, "2026-12-19T00:00:00Z");
}

#[tokio::test]
async fn as_of_rejects_non_rfc3339_with_typed_error() {
    let root = temp_root("asof-bad");
    let store = DurableMemoryStore::open(&root, mock()).expect("open durable");
    let result = store
        .as_of("canary-T", "q", "not-a-time", "2026-12-19T00:00:00Z")
        .await;
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        matches!(result, Err(DurableMemoryError::Operation(_))),
        "invalid valid_at must be a typed error, got {result:?}"
    );
}

// ---- supersede refused (no AiDENs-minted permit) -------------------------

#[tokio::test]
async fn supersede_is_refused_with_typed_error() {
    let root = temp_root("supersede");
    let store = DurableMemoryStore::open(&root, mock()).expect("open durable");
    let result = store.supersede("canary-S", "old-id", "new content").await;
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        matches!(result, Err(DurableMemoryError::Refused { .. })),
        "supersede must be refused without owner permit, got {result:?}"
    );
}
