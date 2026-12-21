# stack-observation

Shared Rust event envelopes, privacy metadata, sequence numbers and process-wide
sink registration for applications that observe the RecursiveIntell stack.

Keep the guard returned by `install_global_sink` alive for the lifetime of a
subscription. Dropping it unregisters only that sink; an event already
snapshotted for delivery can still reach it. Sink callbacks run synchronously
and should return promptly. Use a single resolved copy of this crate in an
application so producers and collectors share the same registrations. Check
`cargo tree -d` when mixing registry and path builds.

Inspect and explicitly apply the privacy policy by calling
`ObservationEnvelope::apply_privacy_policy` before storing or forwarding
events. Redaction uses fixed lists of recognized keys and string patterns, with
ASCII case-insensitive key matching and substring matching for string values.
It is best-effort, not a guarantee that all sensitive data is removed. The
`metadata` constructor records the current process ID. This crate does not
provide a database, network service or delivery guarantee.
