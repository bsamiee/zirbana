# Local session leases

`zirbana-session` tracks leases across live local connections and coordinates expiry and cleanup when holders leave. Callers supply their session work and cleanup operations.

## Use in a Rust project

Add `zirbana-session` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Run `serve` on a Unix listener with a `LeasePolicy` for cleanup grace and idle time. Supply the operation that releases a label's resources and the operation to run when the session becomes idle, and a shutdown future. The server settles in-flight cleanup before returning.

Open a transport and call `Lease::hold` with the session label. Keep the returned connection open through the work it owns. Await `Lease::closed` to observe a lost session. Dropping the lease releases that hold. Shared labels can outlive one disconnected client until their last holder leaves.
