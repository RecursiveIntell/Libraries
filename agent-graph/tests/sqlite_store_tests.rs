//! Runs that are saved in SQLite.
#![cfg(feature = "checkpointing")]

use agent_graph::prelude::*;
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// A directory of its own for one test.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("agent-graph-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> String {
        self.0.join("runs.db").to_str().unwrap().to_string()
    }

    fn open(&self) -> SqliteCheckpointStore {
        SqliteCheckpointStore::new(&self.db()).unwrap()
    }

    fn files(&self) -> usize {
        std::fs::read_dir(&self.0).unwrap().count()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn status(store: &SqliteCheckpointStore, run_id: &str) -> RunStatus {
    store.load_run(run_id).await.unwrap().unwrap().status
}

/// Counts to three, one visit to `think` at a time.
fn counting_loop() -> AgentGraphBuilder {
    AgentGraph::builder()
        .add_node(
            "think",
            node!(|state| async move {
                let n: i64 = state.get_opt("n").await?.unwrap_or(0);
                state.set("n", n + 1).await?;
                Ok(())
            }),
        )
        .add_conditional_edge(
            "think",
            router!(|state| async move {
                let n: i64 = state.get("n").await?;
                Ok((n < 3).then(|| "think".to_string()))
            }),
        )
}

#[tokio::test]
async fn a_loop_runs_to_its_end_and_every_visit_is_recorded() {
    let dir = Dir::new();
    let store = Arc::new(dir.open());
    let graph = counting_loop()
        .with_checkpoint_store(store.clone())
        .build()
        .unwrap();

    let (result, summary) = graph
        .execute_with_summary("think", AgentState::new(), GraphConfig::new())
        .await;

    assert_eq!(result.unwrap().get::<i64>("n").await.unwrap(), 3);
    let run = store.load_run(&summary.run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    let counted: Vec<_> = run
        .attempts
        .iter()
        .map(|attempt| attempt.output.as_ref().unwrap()["n"].clone())
        .collect();
    assert_eq!(counted, [1, 2, 3]);
}

#[tokio::test]
async fn a_database_of_an_earlier_version_is_brought_up_to_date() {
    let dir = Dir::new();
    Connection::open(dir.db())
        .unwrap()
        .execute_batch(
            "CREATE TABLE graph_runs (
                run_id TEXT PRIMARY KEY, graph_name TEXT NOT NULL, status TEXT NOT NULL,
                interrupted TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE graph_attempts (
                attempt_id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES graph_runs(run_id) ON DELETE CASCADE,
                node_id TEXT NOT NULL, attempt INTEGER NOT NULL, input TEXT NOT NULL,
                output TEXT, status TEXT NOT NULL, error TEXT, meta TEXT NOT NULL DEFAULT '{}',
                trace_ctx TEXT, started_at TEXT NOT NULL, finished_at TEXT,
                UNIQUE (run_id, node_id, attempt)
             );
             CREATE INDEX idx_attempts_run ON graph_attempts(run_id);
             INSERT INTO graph_runs VALUES
                ('old', 'g', 'running', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO graph_attempts VALUES
                ('at-1', 'old', 'think', 0, '{}', '{\"n\":1}', 'completed', NULL,
                 '{\"trace_id\":\"t\"}', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:01Z'),
                ('at-2', 'old', 'act', 0, '{\"n\":1}', NULL, 'failed', 'timeout',
                 '{}', NULL, '2026-01-01T00:00:02Z', '2026-01-01T00:00:03Z');",
        )
        .unwrap();

    // The second time, there is nothing left to change.
    for _ in 0..2 {
        let store = Arc::new(dir.open());

        let old = store.load_run("old").await.unwrap().unwrap();
        assert_eq!(old.status, RunStatus::Interrupted);
        assert_eq!(old.attempts.len(), 2);
        assert_eq!(old.attempts[0].attempt_id, "at-1");
        assert_eq!(old.attempts[0].output, Some(serde_json::json!({"n": 1})));
        assert_eq!(old.attempts[0].meta["trace_id"], "t");
        assert_eq!(old.attempts[1].error.as_deref(), Some("timeout"));
        assert!(old.attempts[1].finished_at.is_some());

        let graph = counting_loop()
            .with_checkpoint_store(store)
            .build()
            .unwrap();
        graph.execute("think", AgentState::new()).await.unwrap();
    }
}

#[tokio::test]
async fn opening_the_database_elsewhere_leaves_a_running_graph_alone() {
    let dir = Dir::new();
    let store = Arc::new(dir.open());
    let graph = AgentGraph::builder()
        .add_node(
            "slow",
            node!(|state| async move {
                state.set("started", true).await?;
                while !state.contains("finish").await {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(())
            }),
        )
        .with_checkpoint_store(store.clone())
        .build()
        .unwrap();
    let state = AgentState::new();
    let run = tokio::spawn({
        let state = state.clone();
        async move {
            graph
                .execute_with_summary("slow", state, GraphConfig::new())
                .await
        }
    });
    while !state.contains("started").await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let viewer = dir.open();
    let run_id: String = Connection::open(dir.db())
        .unwrap()
        .query_row("SELECT run_id FROM graph_runs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(status(&viewer, &run_id).await, RunStatus::Running);

    state.set("finish", true).await.unwrap();
    let (result, _) = run.await.unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(status(&viewer, &run_id).await, RunStatus::Completed);
}

#[tokio::test]
async fn a_run_whose_program_is_gone_is_marked_interrupted() {
    let dir = Dir::new();
    let viewer = dir.open();
    let files = dir.files();
    let abandoned = dir.open();
    let run_id = abandoned.create_run("g").await.unwrap();
    drop(abandoned);

    // Also while somebody else has the database open.
    let store = dir.open();

    assert_eq!(status(&store, &run_id).await, RunStatus::Interrupted);
    assert_eq!(status(&viewer, &run_id).await, RunStatus::Interrupted);
    assert_eq!(dir.files(), files, "nothing is left beside the database");
}

#[tokio::test]
async fn a_killed_program_leaves_no_run_behind_as_running() {
    let dir = Dir::new();
    let store = dir.open();
    let run_id = store.create_run("g").await.unwrap();
    // What a program that was killed leaves: the row, and a file nobody locks.
    let conn = Connection::open(dir.db()).unwrap();
    conn.execute("UPDATE graph_runs SET owner = 'killed'", [])
        .unwrap();
    let left_behind = PathBuf::from(format!("{}-runs-killed", dir.db()));
    std::fs::write(&left_behind, "").unwrap();

    let next = dir.open();

    assert_eq!(status(&next, &run_id).await, RunStatus::Interrupted);
    assert!(!left_behind.exists());
}

#[tokio::test]
async fn a_run_marked_interrupted_by_mistake_can_still_report_its_end() {
    let dir = Dir::new();
    let store = dir.open();
    let done = store.create_run("g").await.unwrap();
    let failed = store.create_run("g").await.unwrap();
    // An earlier version does this to every run when it opens the file.
    Connection::open(dir.db())
        .unwrap()
        .execute("UPDATE graph_runs SET status = 'interrupted'", [])
        .unwrap();

    store.complete_run(&done).await.unwrap();
    store.fail_run(&failed, "timeout").await.unwrap();

    assert_eq!(status(&store, &done).await, RunStatus::Completed);
    assert_eq!(status(&store, &failed).await, RunStatus::Failed);
    // An end that was reported is final.
    assert!(store.complete_run(&failed).await.is_err());
}

#[tokio::test]
async fn a_run_that_waits_for_an_answer_is_not_over() {
    let store = SqliteCheckpointStore::new(":memory:").unwrap();
    let run_id = store.create_run("g").await.unwrap();
    let attempt = store
        .record_attempt(&run_id, "ask", 0, &serde_json::Value::Null)
        .await
        .unwrap();
    let question = Interrupt::await_input("which one?".into());
    store.record_interrupt(&attempt, &question).await.unwrap();

    assert!(store.complete_run(&run_id).await.is_err());
    store
        .complete_attempt(&attempt, &serde_json::Value::Null, &HashMap::new())
        .await
        .unwrap();
    assert_eq!(status(&store, &run_id).await, RunStatus::Interrupted);
}
