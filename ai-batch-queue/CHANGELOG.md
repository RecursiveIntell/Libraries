# Changelog

## [Unreleased]
### Fixed
- [ABQ-2] `mark_running` split-lock: combined three separate scheduling `Mutex` fields into single `SchedulingState` struct, held atomically with jobs lock
- Retrying the failed items of a batch runs only those. Before, the executor ran the handler for every item of the batch again
- An item whose handler panics is marked failed and the batch goes on. Before, no batch ran any more until the program was restarted
### Changed
- `executor::spawn` and `spawn_with_interval` accept an `AppHandle` of any Tauri runtime, so an executor can be tested with Tauri's mock app
