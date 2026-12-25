# [LEASES]

`zirbana-leases` holds resources for the processes using them and cleans up after the last one, even when a holder is killed. Cleanup runs in the server, so a caller that must survive a killed server gives the resources a second owner. A shared lease has a key and many holders. An exclusive lease has a handle, one holder and the values its provider returned.

```rust
use core::time::Duration;
use std::path::PathBuf;

use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Outcome, Policy, Stop};
use zirbana_leases::{LeaseError, LeaseKey};

async fn serve(folder: PathBuf) -> Result<Stop, LeaseError> {
    let endpoint = Endpoint { socket: folder.join("leases.sock"), socket_lock: folder.join("leases.sock.lock"), session_lock: folder.join("leases.lock") };
    let listener = endpoint.claim()?.bind()?;
    let policy = Policy { grace: Duration::from_secs(10), idle: Some(Duration::from_mins(1)), .. };
    let clean = async |key: &LeaseKey| std::fs::remove_dir_all(folder.join(key.as_ref()));
    let (Outcome { stop, .. }, _locks) = listener.serve(policy, clean, core::future::pending()).await;
    stop
}
```

## [01]-[SHARED_LEASES]

`Client::hold` keeps a key while the connection lives, or for a stated time that `renew` extends. When the last holder leaves, the server waits `Policy::grace` and calls the cleanup function. A key with a time limit stays until its limit and the grace have both passed. `ReleaseMode::Immediate` skips the wait and returns after cleanup, and `ReleaseMode::Timed` ends a timed hold. `status` lists holders, waiters and failed cleanups. A caller can stop waiting for any call, which cancels its request. A hold that was granted at that moment stays until it is released or the connection ends. `Policy::retry_delay` doubles after each failed cleanup and bounds the pause after an accept that failed for want of descriptors or memory.

`endpoint::Endpoint` starts one server per host on demand. `hold_or_start` connects, or starts the server and proves the process that answers is the one it started. It waits for a server that is stopping and starts the next one after it. The locks it takes keep an idle server from exiting between the connection and the first hold. `connect` returns a client the server has accepted, or `None` when no server answers. `try_reclaim` returns the locks of a server that is gone.

## [02]-[EXCLUSIVE_LEASES]

`server::Exclusive::serve` answers one connection, such as a test runner's standard streams. `Client::attach` reads the key the server announces, `acquire` sends requests together and returns a handle and values for each in their order, and `return_lease` gives one back. `concurrency` bounds acquisitions, and releases beside them. Requests past the bound wait. A request withdrawn by a cancellation, the end of input or a lost lease drops its acquisition, so `acquire` owns what it began until it returns. The server then replies and releases what remains. Failed releases return with their resource. What a dropped acquisition releases in the background can outlast `serve`, so wait for that before the process ends.

## [03]-[PROTOCOL]

Both sides exchange newline-terminated JSON-RPC 2.0. An exclusive server first answers request 0 with its key. Method `fixture` takes `{request, instance, ttl_ms}` and returns `{handle, values}`. Method `release` takes `{handle}`. Notification `$/cancel` with `{id}` cancels a waiting request on both servers, which answers it with code -32800. A server reads on once fewer than its bound of requests wait, so a cancellation or the end of input behind a full bound waits as well. `Client::with_frame_limit` follows a server whose `frame_limit` is raised.
