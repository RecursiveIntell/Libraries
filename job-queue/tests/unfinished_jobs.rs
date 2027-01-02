//! What happens to a job that doesn't get to its end: its handler panics, the
//! program goes away, or somebody else opens the queue while it runs.

#![allow(deprecated)]

use job_queue::events::{
    JobCancelledEvent, JobCompletedEvent, JobFailedEvent, JobProgressEvent, JobStartedEvent,
};
use job_queue::{
    db, JobContext, JobHandler, JobResult, NoopEventEmitter, QueueConfig, QueueError,
    QueueEventEmitter, QueueJob, QueueJobDetails, QueueManager,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Serialize, Deserialize)]
enum Work {
    Finish,
    Panic,
    Sleep(u64),
    WaitForCancel,
    EndTheProgram,
}

impl JobHandler for Work {
    async fn execute(&self, ctx: &JobContext) -> Result<JobResult, QueueError> {
        match self {
            Work::Finish => {}
            Work::Panic => panic!("no such picture: {}", 7),
            Work::Sleep(ms) => tokio::time::sleep(Duration::from_millis(*ms)).await,
            Work::WaitForCancel => {
                while !ctx.is_cancelled().unwrap() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                return Err(QueueError::Cancelled);
            }
            Work::EndTheProgram => std::process::exit(ENDED_BY_JOB),
        }
        Ok(JobResult::success())
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<String>>);

impl Events {
    fn push(&self, kind: &str, job_id: &str, text: &str) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{kind} {job_id} {text}").trim_end().to_string());
    }
}

impl QueueEventEmitter for Events {
    fn emit_job_started(&self, event: JobStartedEvent) {
        self.push("started", &event.job_id, "");
    }
    fn emit_job_completed(&self, event: JobCompletedEvent) {
        self.push("completed", &event.job_id, "");
    }
    fn emit_job_failed(&self, event: JobFailedEvent) {
        self.push("failed", &event.job_id, &event.error);
    }
    fn emit_job_progress(&self, _: JobProgressEvent) {}
    fn emit_job_cancelled(&self, event: JobCancelledEvent) {
        self.push("cancelled", &event.job_id, "");
    }
}

fn open(db_path: &Path) -> QueueManager {
    QueueManager::new(
        QueueConfig::builder()
            .with_db_path(db_path.to_path_buf())
            .with_poll_interval(Duration::from_millis(20))
            .with_heartbeat_interval(Duration::from_millis(50))
            .build(),
    )
    .unwrap()
}

fn add(queue: &QueueManager, id: &str, work: Work) {
    queue.add(QueueJob::new(work).with_id(id.into())).unwrap();
}

fn details(db_path: &Path, id: &str) -> QueueJobDetails {
    let conn = db::open_database(Some(db_path)).unwrap();
    db::get_job_details(&conn, id).unwrap().unwrap()
}

/// Wait until the job has this status, or fail with what it has instead.
fn wait_for(db_path: &Path, id: &str, status: &str) -> QueueJobDetails {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let job = details(db_path, id);
        if job.status.as_str() == status {
            return job;
        }
        assert!(
            Instant::now() < deadline,
            "job '{id}' is {}, not {status}",
            job.status.as_str()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_job_fails_and_the_queue_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    add(&queue, "bad", Work::Panic);
    add(&queue, "good", Work::Finish);
    let events = Arc::new(Events::default());
    let _queue = queue.spawn::<Work>(events.clone());

    wait_for(&db_path, "good", "completed");
    let bad = details(&db_path, "bad");
    assert_eq!(bad.status.as_str(), "failed");
    assert_eq!(
        bad.error_message.as_deref(),
        Some("Job handler panicked: no such picture: 7")
    );
    assert_eq!(
        *events.0.lock().unwrap(),
        [
            "started bad",
            "failed bad Job handler panicked: no such picture: 7",
            "started good",
            "completed good"
        ]
    );
}

#[tokio::test]
async fn process_one_reports_a_panic_as_a_failed_job() {
    let queue = QueueManager::new(QueueConfig::default()).unwrap();
    add(&queue, "bad", Work::Panic);
    let emitter: Arc<dyn QueueEventEmitter> = Arc::new(NoopEventEmitter);

    let job = queue.process_one::<Work>(&emitter).await.unwrap().unwrap();
    assert!(!job.success);
    assert!(job.error.unwrap().contains("no such picture: 7"));
    assert_eq!(queue.count_by_status().unwrap().failed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_job_stops_sending_heartbeats() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    add(&queue, "slow", Work::Sleep(60_000));
    let emitter: Arc<dyn QueueEventEmitter> = Arc::new(NoopEventEmitter);

    let run = queue.process_one::<Work>(&emitter);
    let _ = tokio::time::timeout(Duration::from_millis(300), run).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let last = details(&db_path, "slow").heartbeat_at;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(details(&db_path, "slow").heartbeat_at, last);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_job_can_still_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    add(&queue, "waiting", Work::WaitForCancel);
    add(&queue, "next", Work::Finish);
    let queue = queue.spawn::<Work>(Arc::new(NoopEventEmitter));

    wait_for(&db_path, "waiting", "processing");
    queue.cancel("waiting").unwrap();
    wait_for(&db_path, "next", "completed");
    assert_eq!(details(&db_path, "waiting").status.as_str(), "cancelled");
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_the_queue_again_leaves_a_running_job_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let first = open(&db_path);
    add(&first, "slow", Work::Sleep(800));
    let first_events = Arc::new(Events::default());
    let _first = first.spawn::<Work>(first_events.clone());
    wait_for(&db_path, "slow", "processing");

    let second_events = Arc::new(Events::default());
    let _second = open(&db_path).spawn::<Work>(second_events.clone());
    let job = wait_for(&db_path, "slow", "completed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(job.attempt_count, 1);
    assert_eq!(
        *first_events.0.lock().unwrap(),
        ["started slow", "completed slow"]
    );
    assert!(second_events.0.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_worker_loses_its_job_while_the_queue_is_open_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    let events = Arc::new(Events::default());
    let _queue = queue.spawn::<Work>(events.clone());

    // Two jobs of a worker that was last heard of long ago: one on its first
    // attempt, one on its last.
    let conn = db::open_database(Some(&db_path)).unwrap();
    for (id, attempt) in [("first-try", 1), ("last-try", 3)] {
        conn.execute(
            "INSERT INTO queue_jobs (id, status, data_json, worker_id, heartbeat_at, attempt_count)
             VALUES (?1, 'processing', '\"Finish\"', 'gone', '2020-01-01T00:00:00+00:00', ?2)",
            rusqlite::params![id, attempt],
        )
        .unwrap();
    }

    wait_for(&db_path, "first-try", "completed");
    let error = wait_for(&db_path, "last-try", "failed")
        .error_message
        .unwrap();
    assert!(error.starts_with("Interrupted on attempt 3"), "{error}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(events
        .0
        .lock()
        .unwrap()
        .contains(&format!("failed last-try {error}")));
}

#[test]
fn a_job_always_gets_a_second_attempt_after_an_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let config = QueueConfig::builder()
        .with_db_path(db_path.clone())
        .with_max_retries(0)
        .build();
    db::insert_job(
        &db::open_database(Some(&db_path)).unwrap(),
        "job",
        2,
        &serde_json::json!("Finish"),
    )
    .unwrap();

    for after_open in ["pending", "failed"] {
        // The worker takes the job and is never heard of again.
        db::claim(&db::open_database(Some(&db_path)).unwrap(), "gone").unwrap();
        drop(QueueManager::new(config.clone()).unwrap());
        let job = details(&db_path, "job");
        assert_eq!(job.status.as_str(), after_open);
        assert_eq!(job.worker_id.is_none(), after_open == "pending");
    }
}

// -- The same with real processes: this test program starts itself again. --

const CHILD_DB: &str = "JOB_QUEUE_TEST_CHILD_DB";
const ENDED_BY_JOB: i32 = 42;

/// Not a test of its own: the worker process that the tests below start. It
/// runs jobs until the queue is empty.
#[test]
fn worker_process() {
    let Some(db_path) = std::env::var_os(CHILD_DB) else {
        return;
    };
    let queue = open(Path::new(&db_path));
    let emitter: Arc<dyn QueueEventEmitter> = Arc::new(NoopEventEmitter);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(async { while queue.process_one::<Work>(&emitter).await.unwrap().is_some() {} });
}

fn start_worker_process(db_path: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "worker_process"])
        .env(CHILD_DB, db_path)
        .spawn()
        .unwrap()
}

#[test]
fn a_job_that_ends_the_program_is_given_up_after_its_last_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    add(&queue, "deadly", Work::EndTheProgram);
    add(&queue, "next", Work::Finish);
    drop(queue);

    let launches: Vec<_> = (0..5)
        .map(|_| start_worker_process(&db_path).wait().unwrap().code())
        .collect();
    let killed = Some(ENDED_BY_JOB);
    assert_eq!(launches, [killed, killed, killed, Some(0), Some(0)]);
    let deadly = details(&db_path, "deadly");
    assert_eq!(deadly.status.as_str(), "failed");
    assert!(deadly
        .error_message
        .unwrap()
        .starts_with("Interrupted on attempt 3"));
    assert_eq!(details(&db_path, "next").status.as_str(), "completed");
}

#[test]
fn only_a_job_whose_process_is_gone_is_taken_back_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("q.db");
    let queue = open(&db_path);
    add(&queue, "slow", Work::Sleep(60_000));
    drop(queue);

    let mut worker = start_worker_process(&db_path);
    let running = wait_for(&db_path, "slow", "processing");
    drop(open(&db_path));
    let seen = details(&db_path, "slow");
    worker.kill().unwrap();
    worker.wait().unwrap();
    assert_eq!(seen.status.as_str(), "processing");
    assert_eq!(seen.worker_id, running.worker_id);

    drop(open(&db_path));
    assert_eq!(details(&db_path, "slow").status.as_str(), "pending");
}
