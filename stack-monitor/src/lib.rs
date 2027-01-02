//! # stack-monitor — LLM Activity Monitor for the RecursiveIntell Stack
//!
//! Captures LLM activity from stack crates into a queryable SQLite store.
//!
//! ## Three capture paths
//!
//! 1. **Tracing layer** — subscribes to `tracing` events from stack crates
//! 2. **Event bridge** — implements `llm-pipeline::EventHandler` to capture payload lifecycle
//! 3. **Direct instrumentation** — manual `record()` calls for custom Activity

pub mod event_bridge;
#[cfg(unix)]
pub mod ipc;
pub mod live;
#[cfg(unix)]
pub mod live_ipc;
pub mod models;
pub mod projections;
#[cfg(feature = "semantic-memory-bridge")]
pub mod semantic_memory_observation;
pub mod store;
#[cfg(feature = "tool-runtime-bridge")]
pub mod tool_observation;
pub mod tracing_layer;
pub mod tracing_observation;
pub mod transport;

#[cfg(feature = "agent-graph-bridge")]
pub mod agent_graph_bridge;
#[cfg(feature = "agent-graph-bridge")]
pub mod agent_graph_observation;

pub use event_bridge::{LlmPipelineEventHandler, LlmPipelineObservationHandler};
#[cfg(unix)]
pub use ipc::{
    start_unix_client, start_unix_collector, start_unix_collector_with_live, IpcStats,
    UnixCollectorHandle, UnixMonitorClient, UnixMonitorClientHandle,
};
pub use live::{LiveEvent, LiveHub, LiveReceive, LiveSubscription};
#[cfg(unix)]
pub use live_ipc::{
    start_unix_live_client, start_unix_live_server, LiveIpcError, UnixLiveClientHandle,
    UnixLiveServerHandle, UnixLiveSubscription,
};
pub use models::MonitoredEvent;
pub use projections::{
    CoverageOwnerProjection, CoverageProjection, HealthProjection, ProjectionService,
    TimelineProjection,
};
#[cfg(feature = "semantic-memory-bridge")]
pub use semantic_memory_observation::{
    EmbedderObservationWrapper, SemanticMemoryReceiptObservationSink,
};
pub use store::{ActivityStore, ObservationFilter};
#[cfg(feature = "tool-runtime-bridge")]
pub use tool_observation::ToolObservationSink;
pub use tracing_layer::TracingActivityLayer;
pub use tracing_observation::TracingObservationLayer;
pub use transport::{
    start_collector, start_collector_with_live, CollectorHandle, EmitStatus, MonitorClient,
    ObservationEmitter, TransportStats,
};

/// Whether a log target belongs to one of `prefixes`, or `prefixes` is empty.
///
/// A crate named `llm-pipeline` logs as `llm_pipeline::…`, so hyphens and
/// underscores count as the same.
pub(crate) fn target_matches(target: &str, prefixes: &[String]) -> bool {
    let target = target.replace('-', "_");
    prefixes.is_empty()
        || prefixes
            .iter()
            .any(|prefix| target.starts_with(&prefix.replace('-', "_")))
}

/// Fill `buffer`, however long the other side takes to send. The stream's read
/// timeout only makes sure that `stop` is noticed.
#[cfg(unix)]
pub(crate) fn read_fully(
    stream: &mut std::os::unix::net::UnixStream,
    mut buffer: &mut [u8],
    stop: &std::sync::atomic::AtomicBool,
) -> std::io::Result<()> {
    use std::io::{ErrorKind, Read};

    while !buffer.is_empty() {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        match stream.read(buffer) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Shorten `s` to at most `max` characters, ending in `mark` where it was cut.
///
/// This counts characters, because it runs inside the host program's logging
/// calls: cutting at a byte in the middle of a character would panic there.
pub(crate) fn truncate(s: &str, max: usize, mark: &str) -> String {
    if s.chars().nth(max).is_none() {
        return s.to_string();
    }
    let keep = max.saturating_sub(mark.chars().count());
    s.chars().take(keep).chain(mark.chars()).collect()
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Mutex, MutexGuard, OnceLock};

    static GLOBAL_SINK_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    pub(crate) fn global_sink_guard() -> MutexGuard<'static, ()> {
        match GLOBAL_SINK_TEST_LOCK.get_or_init(|| Mutex::new(())).lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}
