//! Runs the executor itself, in Tauri's mock app.

use ai_batch_queue::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tauri::{test::MockRuntime, App, Listener, Manager};

/// Fails "b" the first time, panics on "bad" and when asked to skip
/// "bad-skip", and skips "has-tags".
struct Handler {
    calls: Arc<Mutex<Vec<String>>>,
    b_fails: AtomicBool,
}

impl BatchItemHandler<String> for Handler {
    async fn process(&self, data: &String, _: &str, _: &str) -> anyhow::Result<ItemResult> {
        self.calls.lock().unwrap().push(data.clone());
        if data == "bad" {
            panic!("unreadable picture");
        }
        if data == "b" && self.b_fails.swap(false, Ordering::SeqCst) {
            anyhow::bail!("timeout");
        }
        Ok(ItemResult::success())
    }

    fn should_skip(&self, data: &String, _: &str) -> bool {
        assert_ne!(data, "bad-skip", "can't read the tags");
        data == "has-tags"
    }
}

struct Running {
    app: App<MockRuntime>,
    calls: Arc<Mutex<Vec<String>>>,
    /// (item, done so far, total) of every progress event.
    progress: Arc<Mutex<Vec<(String, u64, u64)>>>,
}

impl Running {
    fn start() -> Self {
        let app = tauri::test::mock_app();
        app.manage(BatchQueue::<String>::new());
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        app.listen_any("ai_batch:item_progress", move |event| {
            let event: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            seen.lock().unwrap().push((
                event["itemId"].as_str().unwrap().to_string(),
                event["completed"].as_u64().unwrap(),
                event["total"].as_u64().unwrap(),
            ));
        });
        let calls = Arc::new(Mutex::new(Vec::new()));
        let handler = Handler {
            calls: calls.clone(),
            b_fails: AtomicBool::new(true),
        };
        executor::spawn_with_interval(app.handle().clone(), handler, Duration::from_millis(10));
        Self {
            app,
            calls,
            progress,
        }
    }

    fn queue(&self) -> tauri::State<'_, BatchQueue<String>> {
        self.app.state()
    }

    fn enqueue(&self, policy: OverwritePolicy, names: &[&str]) -> String {
        let items = names
            .iter()
            .map(|name| (name.to_string(), name.to_string(), SizeBucket::Small))
            .collect();
        self.queue()
            .enqueue(build_job("model", "caption", policy, items))
            .unwrap()
    }

    fn wait_for(&self, job_id: &str, status: BatchJobStatus) -> BatchJob<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let job = self.queue().get_job(job_id).unwrap();
            if job.status == status {
                return job;
            }
            assert!(Instant::now() < deadline, "the batch is {:?}", job.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn retry_failed_runs_only_the_failed_items() {
    let running = Running::start();
    let id = running.enqueue(OverwritePolicy::Overwrite, &["a", "b", "c"]);
    let first = running.wait_for(&id, BatchJobStatus::CompletedWithErrors);

    running.progress.lock().unwrap().clear();
    running.queue().retry_failed(&id).unwrap();
    let second = running.wait_for(&id, BatchJobStatus::Completed);

    assert_eq!(*running.calls.lock().unwrap(), ["a", "b", "c", "b"]);
    assert_eq!(second.items[0].trial_id, first.items[0].trial_id);
    assert_eq!(
        *running.progress.lock().unwrap(),
        [("b".to_string(), 3, 3)],
        "the items that were already done count as done"
    );
}

#[test]
fn a_panicking_item_fails_and_the_queue_goes_on() {
    let running = Running::start();
    let first = running.enqueue(OverwritePolicy::Overwrite, &["bad", "x"]);
    let second = running.enqueue(OverwritePolicy::Skip, &["bad-skip", "has-tags", "y"]);

    let job = running.wait_for(&first, BatchJobStatus::CompletedWithErrors);
    assert_eq!(job.items[0].status, BatchItemStatus::Failed);
    assert_eq!(
        job.items[0].error.as_deref(),
        Some("Item handler panicked: unreadable picture")
    );
    assert_eq!(job.items[1].status, BatchItemStatus::Completed);

    let job = running.wait_for(&second, BatchJobStatus::CompletedWithErrors);
    assert_eq!(job.items[0].status, BatchItemStatus::Failed);
    assert_eq!(job.items[1].status, BatchItemStatus::Skipped);
    assert_eq!(job.items[2].status, BatchItemStatus::Completed);
    assert_eq!(*running.calls.lock().unwrap(), ["bad", "x", "y"]);
}
