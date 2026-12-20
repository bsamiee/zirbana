# Local sessions and fixtures

`zirbana-session` runs a daemon over asynchronous streams, shares resources between live connections and cleans up each label independently. Fixture relays use the same line-delimited JSON-RPC transport to acquire and release service resources. The crate uses the nightly Rust toolchain pinned by the workspace.

## Session ownership

Run `server::serve` with a stream of accepted connections, a `Policy`, a cleanup callback and a shutdown future. A client can hold several labels on the same connection. Closing a connection starts grace only for labels that lose their last holder. `Client::release_now` waits for cleanup when the release removes the last owner. A timed hold survives its client's disconnect until its deadline or an explicit stop. `Client::renew` extends its deadline. `Client::status` reports the remaining owners and cleanup state.

The Unix `endpoint::Endpoint` owns the rendezvous files. Acquire a claim before preparing the workspace, bind it after preparation, and report readiness once the listener is available. Keep the guard returned by `Bound::serve` through final cleanup. `Endpoint::hold_or_start` serializes startup, verifies the listener's process and releases the rendezvous lock before waiting on admission. `Endpoint::try_reclaim` returns an exclusive guard for abandoned resources.

## Fixture ownership

A `fixture::Client` attaches to a relay and submits a `fixture::Acquisition` to obtain a typed binding. `acquire_all` pipelines requests and returns an outcome in input order. Release a binding by its handle or close the client to release all resources the connection owns. When the input reaches EOF, the relay cancels pending acquisitions and releases resources from acquisitions that finish during shutdown. Final release failures retain their resource and cause.

The relay writes its label in the initial response with ID zero. Send one newline-terminated JSON-RPC 2.0 request per line. Method `fixture` accepts `{request, instance, ttl_ms}` with optional `instance` and `ttl_ms`. A successful acquisition returns `{handle, values}`. Method `release` accepts `{handle}` and returns null on success. A `$/cancel` notification with `{id}` cancels the corresponding acquisition. Cooperative drivers registered through `run_cancellable` receive the request's cancellation token.
