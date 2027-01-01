# [LEASES]

`zirbana-leases` lends temporary resources, such as containers, databases and folders, to the processes that use them. A lease ends when its holder gives it back or when its connection closes, also when the process was killed. A small server on the same computer creates and removes the resources. Callers start it when they need it.

Programs need nightly Rust and Tokio. The server runs on Linux and macOS.

## [01]-[CALLER_AND_SERVER]

Implement `Broker` for what your server lends. For each request, `lend` returns a resource and the values its caller gets. In this program, each lease is a folder of its own, and the closure removes it at the end. `work` is a caller. `serve` is what the same program does for its argument `serve`.

```rust
use core::future::pending;
use core::time::Duration;
use std::env;
use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Serialize;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Broker, Resource};

struct Folders {
    root: PathBuf,
}

impl Broker for Folders {
    type Request = String;
    type Status = ();
    type Error = io::Error;

    async fn lend(&self, name: String, _: CancellationToken) -> io::Result<(impl Resource<Error = io::Error>, impl Serialize)> {
        let folder = self.root.join(name);
        tokio::fs::create_dir(&folder).await?;
        let lent = folder.clone();
        Ok((async move || tokio::fs::remove_dir_all(&folder).await, lent))
    }

    fn status(&self) {}
}

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock") } }

async fn work(folder: &Path) -> Result<(), Box<dyn Error>> {
    let server = async || {
        let mut server = Command::new(env::current_exe()?);
        server.arg("serve").arg(folder).process_group(0).stdin(Stdio::null()).stderr(Stdio::null());
        Ok(server)
    };
    let client = endpoint(folder).connect_or_start(Duration::from_secs(10), server).await?;
    let (mut lease, scratch) = client.lease::<PathBuf>(&"scratch").await?;
    tokio::fs::write(scratch.join("notes"), "gone with this process").await?;
    lease.release().await?;
    Ok(())
}

async fn serve(folder: &Path) -> Result<(), Box<dyn Error>> {
    let folders = Folders { root: folder.to_owned() };
    let _claim = endpoint(folder).claim()?.serve(io::stdout(), &folders, Duration::from_mins(1), pending()).await?;
    folders.drain().await.into_iter().next().map_or(Ok(()), |failure| Err(failure.into()))
}
```

- `Client::lease` turns a connection into one lease, and `Held::release` or a drop ends it. `Held::closed` returns once the server is gone
- `Client::acquire` takes any number of leases over one connection, each with a `Handle`. Dropping the client ends them all
- To stop waiting for `acquire`, drop its future. When the lease arrives later, the next call or `closed` gives it back
- `Endpoint::status` asks a server that runs for your `Status`, and is `None` where none does. It starts none
- `connect_or_start` starts the command with its standard output as the pipe on which the server reports
- `Claim::serve` writes to that pipe that callers can connect, or why they cannot
- `server::report` takes the `Refusal` of a server that ends before that
- Servers that something else starts take `io::sink()` for the report, or a pipe on which `server::wait_ready` waits
- To lend more than one kind of thing, make `Request` an enum, and lend an enum of your own that implements `Resource`
- When a caller leaves before its request is answered, the server lets it finish and then releases the resource
- To end long work early, watch the token `lend` gets, which is cancelled once the caller left
- Implement `Resource` for what its holder can act on
- `Action` is what the holder can ask, such as a restart, and `Answer` the reply, by default nothing
- Callers get the error of a release that failed, and the resource stays leased
- Another attempt follows when they ask once more or their connection closes
- Calls for one lease run in the order they came. After its release, each further one is refused
- Give the server a process group of its own, as here, or Ctrl+C ends it together with its callers

Choose one `Endpoint` per set of resources. Its lock files stand beside the socket: `<socket>.start.lock` for whoever starts a server, `<socket>.server.lock` for the server as long as it lives. For Docker, derive the socket from the user home, program version, daemon ID and selected Docker socket. Pass that Docker socket to the child and confirm that it reaches the expected daemon. Use the same identity for resource labels, the reaper and `try_reclaim`. Keep the `Claim` of `try_reclaim` until removal finishes, as nobody can start a server before.

## [02]-[SHARED_RESOURCES]

Use a `Pool` in the server for what leases need at the same time, such as one database server for many databases. `join` opens the resource for its first member and returns the same value to each later one. A `Member` is a `Resource` that ends when it is dropped, so lend it as it is or keep it in one of yours.

| [INDEX] | [MOMENT]                         | [POOL]                                                                               |
| :-----: | :------------------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | Last member dropped              | Closes the resource after the grace period                                           |
|  [02]   | Last member left through `leave` | Closes the resource at once and answers with the outcome                             |
|  [03]   | Join within the grace period     | Keeps the resource                                                                   |
|  [04]   | Join while it closes             | Waits for the close, then opens the resource again                                   |
|  [05]   | Close failed                     | Keeps the reason in `status` and tries again until it succeeds. A join tries at once |
|  [06]   | Opening failed or was dropped    | Closes what is there after the grace period                                          |
|  [07]   | `recycle` gives a value          | Goes on with that value, for instance after a repair                                 |
|  [08]   | `recycle` answers `None`         | Closes the resource and opens another for whoever joins                              |
|  [09]   | `recycle` fails                  | Refuses the join and leaves the resource with its members                            |

Your implementation of `Shared` closes a resource by its key and by the value that opening it gave, which each further attempt gets too. After an opening that failed or was dropped there is no value, so derive names from the key and accept that part of the resource is absent. Leave `close` out when dropping the value closes it. `recycle` runs before each join of an open resource. Return `None` only when you know that it is lost, as its members lose it then. Name each pool in `Broker::pools`, which is empty by default. `serve` closes what their grace periods end and stays until all of them are settled. A close that keeps failing does not keep the server alive. `Broker::drain` tries what is left once more, pool by pool in your order, and returns the failures. Call it while you hold the `Claim` that `serve` returns, as no other server of the endpoint starts before you drop that.

## [03]-[WHAT_CAN_STAY_BEHIND]

Killed servers forget their leases and remove nothing. `closed` returns to each holder then, and the next caller starts a new server. Between `Endpoint::claim` and `Claim::serve`, remove what a killed server left. No other server of the endpoint runs then, and no caller has a lease. When resources must not wait for a next caller, give them a second owner that outlives the server.

## [04]-[PROTOCOL]

Clients in other languages exchange JSON-RPC 2.0, one message per line. `server::answer` serves one connection of any kind, for instance the standard streams of a process. It leaves the pools of the broker to you: run `Drain::expire` of each beside it, and `Broker::drain` at the end.

| [INDEX] | [METHOD]  | [PARAMETERS]       | [RESULT]           |
| :-----: | :-------- | :----------------- | :----------------- |
|  [01]   | `acquire` | Your `Request`     | `handle`, `values` |
|  [02]   | `perform` | `handle`, `action` | Your `Answer`      |
|  [03]   | `release` | `handle`           | `null`             |
|  [04]   | `status`  | None               | Your `Status`      |

Code -32602 reports invalid parameters, with the path of the field as `data`. An unknown handle has the path `handle`. Failures of your functions have the code -32603. To say more, implement `Broker::refusal` with `Refusal::new`, which sends any value that serializes as `data` under the code -32000. Handles are numbers that no other connection of the server has.

`LeaseError::kind` and `Refusal::kind` say what a failure asks of the caller, in the words of `std::io::ErrorKind`. `Refusal::data` reads what your broker sent as the type you name.
