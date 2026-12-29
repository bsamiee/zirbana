# [LEASES]

`zirbana-leases` lends temporary resources, such as containers, databases and folders, to the processes that use them. A lease ends when its holder gives it back or when its connection closes, also when the process was killed. A small server on the same computer creates and removes the resources. Callers start it when they need it.

Programs need nightly Rust and Tokio. The server runs on Linux and macOS.

## [01]-[CALLER_AND_SERVER]

Implement `Broker` for what your server lends. In this program, each lease is a folder of its own. `work` is a caller. `serve` is what the same program does for its argument `serve`.

```rust
use core::future::pending;
use core::time::Duration;
use std::env;
use std::error::Error;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::report_ready;
use zirbana_leases::{Broker, Lease};

struct Folders {
    root: PathBuf,
}

impl Broker for Folders {
    type Request = String;
    type Resource = PathBuf;
    type Values = PathBuf;
    type Action = ();
    type Status = ();
    type Error = io::Error;

    async fn acquire(&self, name: String, _departed: impl Future<Output = ()>) -> io::Result<(PathBuf, PathBuf)> {
        let folder = self.root.join(name);
        tokio::fs::create_dir(&folder).await?;
        Ok((folder.clone(), folder))
    }

    async fn perform(&self, _: &mut PathBuf, (): ()) -> io::Result<()> { Ok(()) }

    async fn release(&self, folder: &mut PathBuf) -> io::Result<()> { tokio::fs::remove_dir_all(folder).await }

    fn status(&self) {}
}

fn endpoint(folder: &Path) -> Endpoint { Endpoint { socket: folder.join("leases.sock") } }

async fn work(folder: &Path) -> Result<(), Box<dyn Error>> {
    let start = async |report: OwnedFd| {
        let mut server = Command::new(env::current_exe()?);
        server.arg("serve").arg(folder).process_group(0).stdin(Stdio::null()).stdout(report).stderr(Stdio::null()).spawn()
    };
    let mut client = endpoint(folder).connect_or_start(Duration::from_secs(10), start).await?;
    let Lease { handle, values: scratch } = client.acquire::<PathBuf>(&"scratch").await?;
    tokio::fs::write(scratch.join("notes"), "gone with this process").await?;
    client.release(handle).await?;
    Ok(())
}

async fn serve(folder: &Path) -> Result<(), Box<dyn Error>> {
    let listener = endpoint(folder).claim()?.bind()?;
    report_ready(io::stdout(), Ok(()))?;
    listener.serve(&Folders { root: folder.to_owned() }, Duration::from_mins(1), pending()).await;
    Ok(())
}
```

- One `Client` takes any number of leases. Dropping it ends them all
- When a caller leaves before `acquire` answers, the server lets it finish and then releases the resource. To end long work early, wait for `departed` beside it
- A failed `release` is answered, and the resource stays. The server tries again when the connection closes
- `Action` is what a holder can ask of a resource it has, such as a restart
- Calls for one lease run in the order they came. After its release, each further one is refused
- Give the server a process group of its own, as here, or Ctrl+C ends it together with its callers

Choose one `Endpoint` per set of resources. Its lock files stand beside the socket: `<socket>.start.lock` for callers on their way and whoever starts a server, `<socket>.server.lock` for the server as long as it lives. For Docker, derive the socket from the user home, program version, daemon ID and selected Docker socket. Pass that Docker socket to the child and confirm that it reaches the expected daemon. Use the same identity for resource labels, the reaper and `try_reclaim`. Keep both locks returned by `try_reclaim` until removal finishes.

## [02]-[SHARED_RESOURCES]

A `Pool` in the server keeps what several leases need at once, such as one database server for many databases. `join` opens the resource for its first member and returns the same value to each later one. Keep the `Member` in the `Resource` of a lease.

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

Your implementation of `Shared` closes a resource by its key alone, so derive names from the key and accept that part of it is absent. `recycle` runs before each join of an open resource. Return `None` only when you know that it is lost, as its members lose it then. Await `expire` beside `serve`, as it does the closing. Answer `is_settled` of your `Broker` with that of the pool, so the server outlasts the grace period. A close that keeps failing does not keep the server alive. After `serve` returns, `drain` tries what is left once more and returns the failures.

## [03]-[WHAT_CAN_STAY_BEHIND]

A killed server forgets its leases and removes nothing. `Client::closed` returns to each holder then, and the next caller starts a new server. Between `Endpoint::claim` and `report_ready`, remove what a killed server left. No other server of the endpoint runs then, and no caller has a lease. When resources must not wait for a next caller, give them a second owner that outlives the server.

## [04]-[PROTOCOL]

Clients in other languages exchange JSON-RPC 2.0, one message per line. `server::answer` serves one connection of any kind, for instance the standard streams of a process.

| [INDEX] | [METHOD]  | [PARAMETERS]       | [RESULT]           |
| :-----: | :-------- | :----------------- | :----------------- |
|  [01]   | `acquire` | Your `Request`     | `handle`, `values` |
|  [02]   | `perform` | `handle`, `action` | `null`             |
|  [03]   | `release` | `handle`           | `null`             |
|  [04]   | `status`  | None               | Your `Status`      |

The code -32602 reports invalid parameters, with the path of the field as `data`. An unknown handle has the path `handle`. Failures of your functions have the code -32603.
