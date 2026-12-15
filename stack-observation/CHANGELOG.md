# Changelog

## 0.1.0

First publication. This crate is the shared observation contract that `llm-pipeline` 0.3.0 emits into. It has no path dependencies.

### Added

- `ObservationEnvelope` (schema version 1) with producer identity, correlation, sequence, kind, lifecycle, and a bounded JSON payload (`MAX_PAYLOAD_BYTES` = 64 KiB).
- `ObservationSink` plus `install_global_sink` / `clear_global_sink` / `emit_global`. The guard returned by `install_global_sink` unregisters only that sink.
- `next_global_sequence` for one process-wide sequence domain.
- Privacy metadata on the envelope so collectors can see the producer's stated policy before storing or forwarding an event.

This crate does not open a database, bind a port, or promise delivery.
