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

`Client::hold` keeps a key while the connection lives, or for a stated time that `renew` extends. When the last holder leaves, the server waits `Policy::grace` and calls the cleanup function. A key with a time limit stays until its limit and the grace have both passed. `ReleaseMode::Immediate` skips the wait and returns after cleanup, and `ReleaseMode::Timed` ends a timed hold. `status` lists holders, waiters and failed cleanups. A caller can stop waiting for any call, which cancels its request. A hold that was granted at that moment stays until it is released or the connection ends. A failed cleanup runs again when somebody holds its key, and `Outcome::failed_cleanups` returns those that never succeeded. Put a time limit or a retry inside the cleanup function. After a failed accept the server waits a second and accepts again.

`endpoint::Endpoint` starts one server per host on demand. `hold_or_start` connects, or starts the server and proves the process that answers is the one it started. It waits for a server that is stopping and starts the next one after it. The locks it takes keep an idle server from exiting between the connection and the first hold. `connect` returns a client the server has accepted, or `None` when no server answers. `try_reclaim` returns the locks of a server that is gone.

## [02]-[EXCLUSIVE_LEASES]

`server::Exclusive::serve` answers one connection, such as a test runner's standard streams. `Client::attach` reads the key the server announces, `acquire` sends requests together and returns a handle and values or a refusal for each in their order, and `return_lease` gives one back. `acquire` fails as a whole when a request cannot be encoded, which sends nothing, or when the connection breaks. `concurrency` bounds acquisitions, and releases beside them. Requests past the bound wait, and `$/cancel` or a release behind them is still read. At the end of input the server finishes accepted requests, replies and releases what remains. Failed releases return with their resource.

## [03]-[PROTOCOL]

Both sides exchange newline-terminated JSON-RPC 2.0. An exclusive server first answers request 0 with its key. Method `fixture` takes `{request, instance, ttl_ms}` and returns `{handle, values}`. Method `release` takes `{handle}`. Notification `$/cancel` with `{id}` cancels a waiting request on both servers, which answers it with code -32800. Unanswered requests of one connection hold as much memory as `max_pending` frames of the largest size. Past that, the server reads on once one of them is answered. `Client::with_frame_limit` follows a server whose `frame_limit` is raised.
