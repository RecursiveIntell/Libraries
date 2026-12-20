//! D-G5 witness: `append_json_checked` makes check-then-append atomic.
//!
//! Real OS threads race to record a decision for the same request. The check
//! ("is this request still pending?") runs under the same exclusive lock as
//! the append, so exactly one thread wins and every other thread is refused
//! by its own check. The log must end with exactly one record for the request.

use aidens_receipts::{CanonicalEventLog, CanonicalEventLogConfig, CheckedAppendError};
use std::sync::{Arc, Barrier};

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "aidens-checked-append-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    root
}

#[test]
fn racing_checked_appends_exactly_one_wins_and_log_has_one_record() {
    const THREADS: usize = 8;
    const REQUEST: &str = "request-under-race";
    let root = temp_root("race");
    let log = CanonicalEventLog::open(CanonicalEventLogConfig::for_root(&root)).expect("open log");
    let barrier = Arc::new(Barrier::new(THREADS));

    let handles: Vec<_> = (0..THREADS)
        .map(|index| {
            let log = log.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                log.append_json_checked("aidens-contracts", "ApprovalDecisionV1", |records| {
                    // Check: is there already a decision for REQUEST?
                    let taken = records.iter().any(|entry| {
                        entry.body.get("request_id").and_then(|v| v.as_str()) == Some(REQUEST)
                    });
                    if taken {
                        return Err(format!("already decided (seen by thread {index})"));
                    }
                    Ok((
                        format!("decision-{index}"),
                        serde_json::json!({ "request_id": REQUEST, "by": index }),
                    ))
                })
                .map(|_| index)
                .map_err(|error| match error {
                    CheckedAppendError::Refused(reason) => ("refused", reason),
                    CheckedAppendError::Log(error) => ("log", error.to_string()),
                })
            })
        })
        .collect();

    let outcomes: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("thread did not panic"))
        .collect();
    let winners: Vec<_> = outcomes.iter().filter(|o| o.is_ok()).collect();
    let refused: Vec<_> = outcomes.iter().filter_map(|o| o.as_ref().err()).collect();

    assert_eq!(
        winners.len(),
        1,
        "exactly one thread must win: {outcomes:?}"
    );
    assert_eq!(
        refused.len(),
        THREADS - 1,
        "every other thread must be refused by its check"
    );
    assert!(
        refused.iter().all(|(kind, _)| *kind == "refused"),
        "losers must be typed refusals, not log errors: {refused:?}"
    );

    let records = log.list_records().expect("list records");
    let for_request: Vec<_> = records
        .iter()
        .filter(|entry| entry.body.get("request_id").and_then(|v| v.as_str()) == Some(REQUEST))
        .collect();
    assert_eq!(
        for_request.len(),
        1,
        "the log must hold exactly one decision for the request"
    );
    assert!(
        log.verify_chain().expect("chain"),
        "chain must still verify"
    );
    let _ = std::fs::remove_dir_all(&root);
}
