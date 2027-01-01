//! Producers and viewers that stay connected for longer than one event.
#![cfg(unix)]

use stack_monitor::{
    start_unix_client, start_unix_collector, start_unix_live_client, start_unix_live_server,
    ActivityStore, LiveHub, UnixLiveSubscription,
};
use stack_observation::{LifecycleStatus, ObservationEnvelope, ObservationKind};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Longer than the sockets' read timeout of 100 ms.
const PAUSE: Duration = Duration::from_millis(250);

fn event(sequence: u64) -> ObservationEnvelope {
    ObservationEnvelope::metadata(
        "worker",
        "demo",
        "demo",
        sequence,
        ObservationKind::LlmCall,
        LifecycleStatus::Completed,
        "call done",
    )
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_quiet_producer_loses_no_events_also_when_the_collector_restarts() {
    let dir = private_dir();
    let socket = dir.path().join("monitor.sock");
    let store = ActivityStore::open(dir.path().join("store.db")).unwrap();
    let arrived = |count: u64| {
        wait_until(&format!("event {count} did not arrive"), || {
            store.observation_count().unwrap() == count
        })
    };

    let collector = start_unix_collector(&socket, store.clone(), 64).unwrap();
    let (client, handle) = start_unix_client(&socket, 64).unwrap();
    for sequence in 1..=4 {
        client.try_emit(event(sequence)).unwrap();
        arrived(sequence);
        sleep(PAUSE);
    }
    collector.shutdown();
    sleep(PAUSE);
    let collector = start_unix_collector(&socket, store.clone(), 64).unwrap();
    client.try_emit(event(5)).unwrap();
    arrived(5);

    let stats = handle.shutdown();
    assert_eq!((stats.sent, stats.dropped), (5, 0));
    collector.shutdown();
}

/// Publish until the viewer sees an event, since it connects in its own time.
fn next_live_event(hub: &LiveHub, live: &UnixLiveSubscription, sequence: u64) -> bool {
    (0..40).any(|_| {
        hub.publish(event(sequence));
        live.recv_timeout(Duration::from_millis(100))
            .is_ok_and(|seen| seen.observation.producer_sequence == sequence)
    })
}

#[test]
fn a_live_viewer_survives_a_restart_of_the_collector() {
    let dir = private_dir();
    let socket = dir.path().join("live.sock");
    let hub = Arc::new(LiveHub::new(16));
    let server = start_unix_live_server(&socket, hub.clone()).unwrap();
    let (live, client) = start_unix_live_client(&socket, 64).unwrap();
    assert!(next_live_event(&hub, &live, 1));

    server.shutdown();
    sleep(PAUSE);
    let server = start_unix_live_server(&socket, hub.clone()).unwrap();
    assert!(next_live_event(&hub, &live, 2), "nothing after the restart");
    client.shutdown();
    server.shutdown();
}

#[test]
fn a_slow_live_viewer_goes_on_after_missing_events() {
    let dir = private_dir();
    let socket = dir.path().join("live.sock");
    let hub = Arc::new(LiveHub::new(64));
    let server = start_unix_live_server(&socket, hub.clone()).unwrap();
    let (live, client) = start_unix_live_client(&socket, 1).unwrap();
    assert!(next_live_event(&hub, &live, 1));

    // More than the viewer has room for while it is busy.
    for _ in 0..10 {
        hub.publish(event(2));
    }
    sleep(PAUSE);
    assert!(
        next_live_event(&hub, &live, 3),
        "nothing after the overflow"
    );
    client.shutdown();
    server.shutdown();
}
