# [LEASES]

`zirbana-leases` removes temporary resources, such as containers and folders, once the last process that uses them is gone, also when that process was killed. A small server holds the leases and calls your cleanup function. Callers start it when they need it, and it ends when nobody does.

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
    let (outcome, locks) = listener.serve(policy, clean, pending()).await;
    drop(locks?);
    outcome.stop?;
    Ok(())
}
```

`work` is the caller, and `serve` is what the same program does for its argument `serve`. The package needs nightly Rust and Tokio. The server runs on Linux and macOS.

## [01]-[ORDER_OF_WORK]

Hold first, then create, so that a process killed in between leaves nothing behind. The cleanup can then run before anything was created, and has to accept an absent resource.

Derive the name or a label of each resource from its key, as the cleanup function receives the key alone. Keys are any text without control characters, so check one that comes from elsewhere before you use it as a path. `LeaseKey::of_this_process` holds the number and the start time of the process, which no later process shares.

Keep the `Client`. It holds the lease through its connection, and dropping it lets go.

## [02]-[SHARED_LEASES]

One key can have many holders, and its resource goes after the last one.

| [INDEX] | [HOLD]                | [LASTS_UNTIL]                                 | [THEN]                        |
| :-----: | :-------------------- | :-------------------------------------------- | :---------------------------- |
|  [01]   | `hold` without a time | Release, or end of its connection             | Cleanup after `Policy::grace` |
|  [02]   | `hold` with a time    | Time is over, whether or not the caller lives | Cleanup at once               |
|  [03]   | Both on one key       | Later of both                                 | Cleanup                       |

- Holds during the grace take over the resource as it is
- `renew` and another timed `hold` lengthen the time and never shorten it. `renew` is refused once the time is over
- `ReleaseMode::Immediate` skips the grace. When nobody else holds the key, it returns after the cleanup, with its failure
- `ReleaseMode::Timed` ends a timed hold, from any connection
- Holds that arrive during a cleanup wait for its end, and their callers create the resource anew
- Dropped calls are cancelled. A hold granted in that moment stays until release or the end of the connection

Paused processes keep their connection and their leases.

## [03]-[FAILED_CLEANUP]

A failed cleanup is not repeated by itself. `status` shows the key with the reason, and the next `hold` of the key tries the cleanup again and is refused if it fails again. Put retries and a time limit into the cleanup function: one cleanup runs at a time unless you raise `cleanup_concurrency`, so one that hangs holds back all others.

A key that failed does not keep an idle server alive. When the server ends, `Outcome::failed_cleanups` returns the keys that were never cleaned, with their errors.

## [04]-[SERVER]

`hold_or_start` connects, or starts one server for the endpoint however many callers arrive at once. Its time covers both. `start` has to return the server's own process, which `report_ready` answers through the given descriptor. When a wrapper starts the server as its own child, the call fails and kills the wrapper alone. Give the server a process group of its own, or Ctrl+C ends it together with its callers.

| [INDEX] | [SERVER_ENDS]                   | [LEASES]                                                                                   |
| :-----: | :------------------------------ | :----------------------------------------------------------------------------------------- |
|  [01]   | Idle for `Policy::idle`         | None, except keys with a failed cleanup                                                    |
|  [02]   | Its `shutdown` future completes | Due cleanups run. The rest is in `Outcome::remaining`, or cleaned with `clean_on_shutdown` |
|  [03]   | Killed, or machine loses power  | Forgotten, and nothing is cleaned                                                          |

After a kill, `Client::closed` returns to each holder. The next caller starts a new server, which knows none of the earlier leases. Remove what is left between `Endpoint::claim` and `report_ready`: no other server of the endpoint runs then, and no caller has a lease. The same work belongs after `serve` while you keep the returned locks, which hold back the next server. When resources must not wait for a next caller, give them a second owner that outlives the server.

`connect` reaches a running server without starting one, for `status`. A connection that asks for no hold is closed after `connection_timeout`, which is `idle` if you state none. Without `idle`, the server runs until its shutdown. `try_reclaim` returns the locks of an endpoint whose server is gone.

When the server has no file descriptor left, it runs on and new callers wait. Raise its limit, as every connection takes one. Unix limits the path of a socket to about 100 bytes, and `claim` refuses a longer one.

## [05]-[EXCLUSIVE_LEASES]

`server::Exclusive` gives each request a resource of its own, such as a database for one test. It serves one connection, for instance the standard streams of a process that a test runner started. `acquire` creates a resource and returns the values its user needs. `release` removes it when the user returns the lease, when its `ttl_ms` is over, or when the connection ends, also through a killed test runner.

- Users get the error of a failed `release` and can return the lease again. The end of the connection tries it once more
- `ExclusiveOutcome::unreleased` holds each resource that could not be released, with its error
- Requests end when their user cancels them, ends its input or loses the connection. `serve` then drops their acquisition, so `acquire` has to undo what it began when it is dropped. Wait for such work after `serve`, before the process ends
- `concurrency` bounds acquisitions, and releases beside them. Further requests wait, and can be cancelled meanwhile

If this process is killed, nothing is released. Let it hold a shared lease whose cleanup removes all its resources, and pass `Client::closed` of that lease as `lost`. When the other server goes, `serve` then releases everything and ends with `LeaseError::LeaseLost`.

In Rust, `Client::attach` reads the key the server announces, `acquire` asks for any number of leases together and returns a lease or a refusal for each in their order, and `return_lease` gives one back. `acquire` fails as a whole if one request cannot be encoded, before any is sent, or if the connection breaks.

## [06]-[PROTOCOL]

Clients in other languages exchange JSON-RPC 2.0, one message for each line of at most 1 MiB, or `frame_limit`.

| [INDEX] | [METHOD]  | [SERVER]  | [PARAMETERS]                                              | [RESULT]                |
| :-----: | :-------- | :-------- | :-------------------------------------------------------- | :---------------------- |
|  [01]   | `hold`    | Shared    | `key`, optional `ttl_ms`                                  | Key                     |
|  [02]   | `renew`   | Shared    | `key`, `ttl_ms`                                           | `null`                  |
|  [03]   | `release` | Shared    | `key`, optional `mode`: `grace`, `immediate`, `timed`     | `null`                  |
|  [04]   | `status`  | Shared    | None                                                      | `connections`, `leases` |
|  [05]   | `ping`    | Shared    | None                                                      | `null`                  |
|  [06]   | `fixture` | Exclusive | `request`, optional `instance`: `shared`, `own`, `ttl_ms` | `handle`, `values`      |
|  [07]   | `release` | Exclusive | `handle`                                                  | `null`                  |

Exclusive servers start with an unasked answer to request 0, whose result is their key. Notification `$/cancel` with an `id` cancels a waiting request, which is answered with code -32800. Unanswered requests of a connection can take `max_pending` times `frame_limit`, 16 MiB by default. Beyond that, the server reads nothing until one is answered, cancellations and releases included.
