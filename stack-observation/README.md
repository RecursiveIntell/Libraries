# stack-observation

Shared Rust event envelopes, privacy metadata, sequence numbers and process-wide
sink registration for applications that observe the RecursiveIntell stack.

Keep the guard returned by `install_global_sink` alive for the lifetime of a
subscription. Dropping it unregisters only that sink. Use a single resolved
copy of this crate in an application so producers and collectors share the
same registrations. Check `cargo tree -d` when mixing registry and path builds.

Inspect the privacy policy before storing or forwarding events. This crate
does not provide a database, network service or delivery guarantee.
