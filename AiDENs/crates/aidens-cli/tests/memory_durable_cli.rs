//! Black-box CLI witnesses for `aidens memory` (RED first).
//!
//! These drive the real `aidens` binary (`CARGO_BIN_EXE_aidens`) and assert
//! hit identity and count from its JSON output, never just exit status.
//! The embedder is passed explicitly (`--embedder mock`); production default
//! is Ollama nomic-embed-text and is never silently swapped.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_aidens")
}

fn temp_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "aidens-cli-memory-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ))
}

fn unique_canary(label: &str) -> String {
    format!(
        "CANARY-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    )
}

/// Run `aidens memory <sub> --root <root> --embedder mock <rest...>`.
/// Returns (exit_success, stdout, stderr).
fn run(sub: &str, root: &std::path::Path, rest: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .arg("memory")
        .arg(sub)
        .arg("--root")
        .arg(root)
        .arg("--embedder")
        .arg("mock")
        .args(rest)
        .output()
        .expect("spawn aidens");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn hit_ids(stdout: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(stdout).expect("search stdout is JSON");
    v["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .map(|h| h["fact_id"].as_str().expect("fact_id").to_string())
        .collect()
}

#[test]
fn cli_add_then_search_same_namespace_returns_exactly_the_added_fact() {
    let root = temp_root("roundtrip");
    let canary = unique_canary("A");
    let (ok, add_out, add_err) = run("add", &root, &["--ns", "canary-A", &canary]);
    assert!(ok, "add failed: {add_err}");
    let added: serde_json::Value = serde_json::from_str(&add_out).expect("add JSON");
    let added_id = added["fact_id"].as_str().expect("fact_id").to_string();

    let (ok, search_out, search_err) = run("search", &root, &["--ns", "canary-A", &canary]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(ok, "search failed: {search_err}");
    assert_eq!(
        hit_ids(&search_out),
        vec![added_id],
        "expected exactly the added fact"
    );
}

#[test]
fn cli_namespace_isolation_zero_hits_in_other_namespace() {
    let root = temp_root("iso");
    let canary = unique_canary("iso");
    let (ok, _, e) = run("add", &root, &["--ns", "canary-A", &canary]);
    assert!(ok, "add failed: {e}");
    let (_, out_b, _) = run("search", &root, &["--ns", "canary-B", &canary]);
    let (_, out_a, _) = run("search", &root, &["--ns", "canary-A", &canary]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(hit_ids(&out_b).is_empty(), "namespace leak: {out_b}");
    assert_eq!(hit_ids(&out_a).len(), 1, "positive control must hit");
}

#[test]
fn cli_restart_persistence_new_process_finds_canary() {
    let root = temp_root("restart");
    let canary = unique_canary("restart");
    let (ok, _, e) = run("add", &root, &["--ns", "canary-R", &canary]);
    assert!(ok, "add failed: {e}");
    // Each `run` is a fresh OS process: the restart analogue.
    let (ok, out, e) = run("search", &root, &["--ns", "canary-R", &canary]);
    let _ = std::fs::remove_dir_all(&root);
    assert!(ok, "search after restart failed: {e}");
    assert_eq!(hit_ids(&out).len(), 1, "restart lost the canary: {out}");
}

#[test]
fn cli_refuses_canonical_operator_db_as_root() {
    let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
    let canonical = home.join(".ares").join("semantic-memory.db");
    let (ok, _, stderr) = run("add", &canonical, &["--ns", "x", "should-not-write"]);
    assert!(!ok, "canonical root must be refused by the CLI");
    assert!(
        stderr.contains("durable-memory-refused"),
        "typed refusal expected, got: {stderr}"
    );
}

#[test]
fn cli_as_of_discloses_degradation_for_plain_fact() {
    // Measured owner behavior: a plain add_fact is returned by the temporal leg
    // but MUST be disclosed as degraded (temporal-downgrade), never exact.
    let root = temp_root("asof");
    let canary = unique_canary("asof");
    let (ok, _, e) = run("add", &root, &["--ns", "canary-T", &canary]);
    assert!(ok, "add failed: {e}");
    let (ok, out, e) = run(
        "as-of",
        &root,
        &[
            "--ns",
            "canary-T",
            "--valid-at",
            "2026-12-19T00:00:00Z",
            "--recorded-before",
            "2026-12-19T23:59:59Z",
            &canary,
        ],
    );
    let _ = std::fs::remove_dir_all(&root);
    assert!(ok, "as-of failed: {e}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("as-of JSON");
    assert_eq!(v["result_count"], 1, "plain fact must be returned: {out}");
    assert_eq!(v["degraded"], true, "must be disclosed degraded: {out}");
    assert!(
        v["degradation"]
            .as_array()
            .expect("degradation array")
            .iter()
            .any(|d| d == "temporal-downgrade"),
        "temporal-downgrade must be disclosed: {out}"
    );
}

#[test]
fn cli_as_of_rejects_non_rfc3339_with_typed_error() {
    let root = temp_root("asof-bad");
    let (ok, _, stderr) = run(
        "as-of",
        &root,
        &[
            "--ns",
            "canary-T",
            "--valid-at",
            "not-a-time",
            "--recorded-before",
            "2026-12-19T00:00:00Z",
            "q",
        ],
    );
    let _ = std::fs::remove_dir_all(&root);
    assert!(!ok, "invalid valid-at must fail");
    assert!(
        stderr.contains("durable-memory-operation-failed:as-of"),
        "typed as-of error expected, got: {stderr}"
    );
}

#[test]
fn cli_supersede_is_refused_with_typed_error() {
    let root = temp_root("supersede");
    let (ok, _, stderr) = run(
        "supersede",
        &root,
        &["--ns", "canary-S", "--fact-id", "x", "new"],
    );
    let _ = std::fs::remove_dir_all(&root);
    assert!(!ok, "supersede must not succeed without an owner permit");
    assert!(
        stderr.contains("durable-memory-refused"),
        "typed refusal expected, got: {stderr}"
    );
}
