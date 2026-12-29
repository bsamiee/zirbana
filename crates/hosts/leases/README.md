# [LEASES]

`zirbana-leases` removes temporary resources, such as containers and folders, once the last process that uses them is gone, also when that process was killed. A small server on the same computer holds the leases and calls your cleanup function. Callers start it when they need it.

Programs need nightly Rust and Tokio. The server runs on Linux and macOS.

## [01]-[CALLER_AND_SERVER]

`work` is the caller, which keeps notes in a folder that goes with its process. `serve` is what the same program does for its argument `serve`.

```rust
#![feature(default_field_values)]

use core::future::pending;
use core::time::Duration;
use std::env;
use std::error::Error;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Policy, report_ready};
use zirbana_leases::{LeaseKey, ReleaseMode};

fn endpoint(folder: &Path) -> Endpoint {
    Endpoint { socket: folder.join("leases.sock"), socket_lock: folder.join("leases.sock.lock"), session_lock: folder.join("leases.lock") }
}

async fn work(folder: &Path) -> Result<(), Box<dyn Error>> {
    let key = LeaseKey::of_this_process()?;
    let start = async |report: OwnedFd| {
        let mut server = Command::new(env::current_exe()?);
        server.arg("serve").arg(folder).process_group(0).stdin(Stdio::null()).stdout(report).stderr(Stdio::null()).spawn()
    };
    let mut lease = endpoint(folder).hold_or_start(&key, Duration::from_secs(10), start).await?;
    let scratch = folder.join(key.to_string());
    tokio::fs::create_dir_all(&scratch).await?;
    tokio::fs::write(scratch.join("notes"), "gone with this process").await?;
    lease.release(&key, ReleaseMode::Immediate).await?;
    Ok(())
}

async fn serve(folder: &Path) -> Result<(), Box<dyn Error>> {
    let listener = endpoint(folder).claim()?.bind()?;
    report_ready(io::stdout(), Ok(()))?;
    let clean = async |key: &LeaseKey| match tokio::fs::remove_dir_all(folder.join(key.to_string())).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    };
    let policy = Policy { grace: Duration::from_secs(10), idle: Some(Duration::from_mins(1)), .. };
    let (outcome, _claim) = listener.serve(policy, clean, pending()).await;
    outcome.stop?;
    Ok(())
}
```

- Hold first, then create, so that a process killed in between leaves nothing behind. The cleanup has to accept an absent resource
- Derive the name of each resource from its key, because the cleanup function receives nothing else
- Check a key that comes from elsewhere before you use it as a path
- Keep the `Client`. Its connection holds the lease, and dropping it lets go
- Give the server a process group of its own, as here, or Ctrl+C ends it together with its callers

Choose one `Endpoint` per cleanup scope. For Docker, derive the socket and both lock paths from the user home, program version, daemon ID and selected Docker socket. Pass that socket to the child and confirm that it reaches the expected daemon before cleanup. Use the same identity for resource labels, the reaper and `try_reclaim`. Keep both locks returned by `try_reclaim` until removal finishes.

## [02]-[SHARED_LEASES]

One key can have many holders, and its resource goes after the last one. Create the resource only if it is absent, because another holder can have made it.

| [INDEX] | [HOLD]                | [LASTS_UNTIL]                                   | [THEN]                        |
| :-----: | :-------------------- | :---------------------------------------------- | :---------------------------- |
|  [01]   | `hold` without a time | `release`, or end of its connection             | Cleanup after `Policy::grace` |
|  [02]   | `hold` with a time    | Time is over, also while its caller still works | Cleanup at once               |
|  [03]   | Both on one key       | Later of both                                   | Cleanup                       |

Timed holds on one key share the latest deadline. `renew` can extend it before it expires. `ReleaseMode::Timed` ends that hold and preserves any grace period left by a connection.

During the grace period, a new holder can take over the resource. `ReleaseMode::Immediate` releases the caller's connection hold without waiting for grace. Other holders keep the resource.

Once the last hold and its grace period expire, a new `hold` waits for cleanup, even when other keys occupy every cleanup slot. If cleanup fails, the waiting callers receive the failure. The next `hold` retries cleanup.

One cleanup runs at a time unless you raise `Policy::cleanup_concurrency`. If it hangs, it holds back all others, so give your function a time limit. The server ends after `Policy::idle` without a lease. State a `connection_timeout` too, or a silent connection keeps it running. Without that setting, it runs until its `shutdown` future completes.

## [03]-[WHAT_CAN_STAY_BEHIND]

- `status` shows which cleanups failed and why
- After a `shutdown`, resources that are still held stay, unless you set `Policy::clean_on_shutdown`. `Outcome` lists them and the failed ones
- Killed servers forget their leases and clean nothing. `Client::closed` returns to each holder then, and the next caller starts a new server

Between `Endpoint::claim` and `report_ready`, remove what a killed server left. No other server of the endpoint runs then, and no caller has a lease. When resources must not wait for a next caller, give them a second owner that outlives the server.

## [04]-[EXCLUSIVE_LEASES]

`server::Exclusive` gives each request a resource of its own, such as a database for one test. It serves one connection, for instance the standard streams of a process. Your function `acquire` creates a resource and returns the values its user needs. Your function `release` removes it when the user returns it, when its time is over, or when the connection ends. In Rust, the user calls `Client::attach`, `acquire` and `return_lease`.

- When the user cancels or disconnects, `acquire` is dropped and has to undo what it began. Wait for that work before the process ends
- If the server cannot encode a grant within the frame limit, it releases the resource
- Dropping a Rust acquisition queues cancellations for the batch, including received grants. Drive the client to send them or close it
- At `max_pending`, the server refuses new requests as busy and continues reading cancellations
- `serve` returns each resource that could not be released
- If this process is killed, nothing is released. Let it hold a shared lease whose cleanup removes all its resources

Pass `Client::closed` of that shared lease as `lost`, and `serve` releases everything when the other server goes.

## [05]-[PROTOCOL]

Clients in other languages exchange JSON-RPC 2.0, one message for each line of at most 1 MiB.

| [INDEX] | [METHOD]  | [SERVER]  | [PARAMETERS]                                              | [RESULT]                |
| :-----: | :-------- | :-------- | :-------------------------------------------------------- | :---------------------- |
|  [01]   | `hold`    | Shared    | `key`, optional `ttl_ms`                                  | Key                     |
|  [02]   | `renew`   | Shared    | `key`, `ttl_ms`                                           | `null`                  |
|  [03]   | `release` | Shared    | `key`, optional `mode`: `grace`, `immediate`, `timed`     | `null`                  |
|  [04]   | `status`  | Shared    | None                                                      | `connections`, `leases` |
|  [05]   | `ping`    | Shared    | None                                                      | `null`                  |
|  [06]   | `fixture` | Exclusive | `request`, optional `instance`: `shared`, `own`, `ttl_ms` | `handle`, `values`      |
|  [07]   | `release` | Exclusive | `handle`                                                  | `null`                  |

Exclusive servers start with an unasked answer to request 0, whose result is their key. Notification `$/cancel` with an `id` cancels a waiting request, which is answered with code -32800. On an exclusive server it also returns a grant already sent for that ID until the client reuses the ID.
