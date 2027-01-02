# Changelog

## [Unreleased]
### Fixed
- `resume` goes on where the run paused. Before, it started the paused step again and then paused again, so a pause before a step never ended, and a pause after a step ran that step twice. The returned checkpoint now says where to go on (`resume_before`, `iteration`, `active_nodes`).
- A step that asks for a pause is no longer retried by its retry policy.
- Keys with a reducer are no longer counted twice. Parallel branches and subgraphs pass on the updates they made instead of their whole value, and a retried step starts from the value before its first try.
- A subgraph's own reducers no longer stay active in the parent graph.
- `Navigation::Send` runs one branch for each `SendOp`, with that op's values in the branch's state. Before, all ops to one node became a single run without the values.
- `SqliteCheckpointStore` accepts a second visit to the same step, so loops run. Existing databases are updated when they are opened.
- Opening a `SqliteCheckpointStore` no longer marks runs of another open store as interrupted, and a run that was marked by mistake can still report its end.
- [AG-1] Transaction lost-update anomaly: added version counter to `AgentState` with conflict detection on `commit()`
- [PATH-1] Path dependency normalized from `../../Libraries/stack-ids` to `../stack-ids`
### Changed
- [AG-2] Decomposed `graph.rs` monolith (1539 lines) into `graph.rs`, `builder.rs`, and `engine.rs`
- `commit()` now returns `Result<(), AgentGraphError>` instead of `()` (breaking change for callers)
### Added
- `AgentGraph::resume_with_interrupt`, for graphs that pause more than once.
- `Reducer::difference`, an optional method that lets a parallel branch pass on only what it added with `AgentState::update`.
- Test for concurrent transaction conflict detection
