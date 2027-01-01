# Changelog

## [Unreleased]
### Fixed
- [JQ-1] `cancel_job()` TOCTOU race condition: replaced two-step SELECT+UPDATE with atomic UPDATE+affected check
- [PATH-1] Path dependency normalized from `../../Libraries/stack-ids` to `../stack-ids`
- A job handler that panics now fails its own job, with the panic's text as the error, and the queue goes on. Before, no other job ran until the program was restarted
- Opening a queue that is already open elsewhere no longer restarts the jobs that are running there. Open queues are told apart by a lock on a small file beside the database, `<database>-open`; after a crash, interrupted jobs are still requeued at once
- A job that crashes or closes the program uses up an attempt, and is marked failed once it has used up `max_retries` (at least two attempts). Before, it was started again on every launch
- `process_one` takes back jobs whose worker went silent, as the background loop does
- A result that could not be saved is logged
### Added
- Test for cancel-after-complete returning accurate status
