# [REVERSE_PROXY]

`zirbana-reverse-proxy` switches traffic between backends. On a running Traefik proxy, one call asks the new backends whether they are ready, waits until Traefik has loaded the new routes, drains the old backends and returns to the previous routes when any of that fails. On a TCP listener of your own, it [forwards connections](#07-tcp_listeners) to a backend that can change while it serves.

It starts neither Traefik nor your backends. [Handover](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with it.

## [01]-[MOVE_TRAFFIC]

```toml
[dependencies]
fs-err = "3"
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["macros", "rt"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-reverse-proxy = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
```

Build with the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This program moves `orders.example.com` to the address you pass it. Traefik runs in the container `traefik` and reads its routes from the folder `/routes` there.

```rust
#![feature(default_field_values)]

use core::error::Error;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;
use std::{env, io};

use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Namespace};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{Administration, Backend, Expected, Probe, Proxy, Release, Route, RouteError, Switch, Switched};

const CHANGE: &str = "orders.json";
const HTTPS: EntryPoint<'static> = EntryPoint { name: "websecure", port: 443, terminates_tls: true, .. };

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Route(#[from] RouteError),
}

async fn save(change: &Switch) -> Result<(), Failure> { Ok(fs_err::write(CHANGE, serde_json::to_vec(change)?)?) }

async fn release(proxy: &Proxy<Container<'_>>, backend: SocketAddr) -> Result<Switched<Failure>, Box<dyn Error>> {
    let earlier = match fs_err::read(CHANGE) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        saved => Some(serde_json::from_slice::<Switch>(&saved?)?),
    };
    let probe = Probe { path: "/ready".to_owned(), interval: Duration::from_secs(5), timeout: Duration::from_secs(2), expected: Expected::Success };
    let route = Route { entry_point: HTTPS, host: Some("orders.example.com"), backends: vec![Backend { endpoint: backend.into(), probe: Some(probe) }], .. };
    let release = Release { file: "orders", routes: vec![route], drain_timeout: Duration::from_mins(5), .. };

    Ok(proxy.switch(release, earlier.as_ref(), Duration::from_secs(30), save).await?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let backend: SocketAddr = env::args().nth(1).ok_or("state the address of the new backend")?.parse()?;
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let host = Container { docker: &docker, namespace: Namespace::new("orders"), id: "traefik".to_owned(), concurrency: NonZero::<usize>::MIN };
    let proxy = Proxy { host, administration: Administration { .. }, directory: "/routes".to_owned() };
    release(&proxy, backend).await?.drain?.idle.into_iter().for_each(|old| println!("{old} can stop"));
    Ok(())
}
```

`switch` works in this order:
1. It asks every backend that has a `Probe`, from the network of the proxy
2. It passes the `Switch` to `save`, as `Stage::Switching`. From here on, the saved value says how to go back
3. It writes `orders.yml` and waits until Traefik has loaded it, here for up to 30 seconds
4. It waits until the connections to the old backends end, for up to the `drain_timeout` of the release they came with
5. It passes the `Switch` to `save` again, as `Stage::Serving` with the routes that serve now. That happens after a failure too

When the routes already serve, it saves and writes nothing. A request to Traefik gets the time that is left and at most 30 seconds. The last one of a phase gets 5 seconds, so it can end after the limit.

## [02]-[OLD_BACKENDS]

New requests go to the new backends as soon as Traefik loads the file. Open requests, downloads and WebSockets stay at their old backend for as long as it runs, and stopping it cuts them.

`Drain` sorts the old backends by what still reaches them. Running out of time is no error. When nobody could count the connections, `Switched::drain` holds the reason, and the new routes serve all the same. The next `switch` with the saved value counts them again, also for unchanged routes:
- `idle` names those that can stop
- `connected` names those with open connections. A WebSocket can last for hours, so decide how long you wait and call `Proxy::drain` again
- `routed` names those another route still leads to. Leave them running

Use distinct files and hostnames for concurrent previews. Serialize changes to one file. When files share a backend, coordinate its removal with all writers. Another writer can start routing to it after a drain returns.

## [03]-[FAILURES]

Store what `save` receives, and pass the last value to the next call for the file. It is always what a restart, a removal or the next release needs:
- After an interruption it is still `Stage::Switching`. The next `switch` takes over and drains the backends of both attempts. `resume` serves the routes from before
- After a success it keeps the way back in `Switch::previous`, for `restore`. Once the old backends are gone, store what `Switch::settled` returns
- After a failure it holds the previous routes

`SwitchError` says where traffic goes:

| [INDEX] | [ERROR]      | [TRAFFIC]                          | [NEXT]                                                                             |
| :-----: | :----------- | :--------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Refused`    | Previous backends, nothing changed | Repair what the failure names                                                      |
|  [02]   | `Returned`   | Previous backends                  | Read in `drain` whether the new ones can stop                                      |
|  [03]   | `Unrestored` | Unknown                            | Stop no backend, repair what `restoring` names, then call `restore`                |
|  [04]   | `Unsaved`    | New backends                       | Repair the storage and call `switch` again. The old value still holds the way back |

- `restore` returns to the previous routes of a saved switch, also after it succeeded, for example when a later step of your release fails
- `withdraw` takes files out of service together and drains what only they led to, each backend for the time its own release gave it. Pass `Switch::unrecorded` for a file whose `Switch` you lost
- `resume` puts recorded switches back into service after a restart of the host. If a backend stays unready until the limit, the error names it

One invalid file in the folder keeps Traefik from loading any change, in other files too. The error quotes what Traefik logged about it.

When a hostname changes its entry point, visitors may reach the new one before a failure. List the entry points that serve the same audience in `Release::interchangeable`, and the previous backends answer at both after a return from routes that were live. A private route can then share the hostname and path without becoming public.

## [04]-[ROUTES]

- Files change as a whole, so give each hostname that you release separately its own. A file without routes is removed
- `/api` matches `/api` and `/api/users` and not `/apis`. Longer paths win, and the backend receives the path unchanged
- `*.example.com` covers one label. A route that names the full host wins over it, and one without a host matches every host
- `methods` narrows a route to some HTTP methods. It wins over the same route without them and loses to a longer path
- `request_headers` sets headers on what the backend receives
- Backends speak plain HTTP. Name them by socket or, with `Endpoint::Name`, by any name the proxy can resolve
- Traefik skips a backend whose `Probe` fails until it recovers
- `Expected::Answer` also accepts a 4xx, except 408 and 429, and holds the backend to that status from then on
- Without `response_timeout`, visitors wait forever for a backend that accepts and never answers. With it they get 504

Set `Release::revision` to tell the traffic of releases apart in Traefik's metrics. Each changed route then leads to a service of its own, and `revision` reads the label back from the names of route and service. With `Release::verified`, backends that kept their endpoint are not asked again and unchanged routes keep their service. Pass it only when the same programs still run behind those endpoints.

With the feature `opentelemetry`, `Proxy::traffic` reads those metrics and returns them as OpenTelemetry:
- `Traffic::services` names the services that answered a route since Traefik started, old releases included
- `Traffic::metrics` returns requests, 5xx answers and durations of one service. They count from `since`, or from the start of Traefik
- Without a request, a service counts zero. It has no metrics when `failures` names a part of the metrics that could not be read

`Proxy::install` writes files without a way back, for routes that need none. `Routes::render` gives the content of a file that Traefik reads at its start.

## [05]-[TRAEFIK]

Start Traefik with the command of `Startup`. The tests of this package run on Traefik 3.8.3.

```rust
#![feature(default_field_values)]

use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};

pub fn command() -> Vec<String> {
    let entry_points = [EntryPoint { name: "web", port: 80, .. }, EntryPoint { name: "websecure", port: 443, terminates_tls: true, .. }];
    let resolver = Resolver { name: "public", email: "ops@example.com", directory: None, http: "web", https: "websecure" };
    Startup { routes: "/routes", entry_points: &entry_points, resolver: Some(resolver), metrics: true, .. }.command().into()
}
```

Declare each entry point once and use the same value in its routes. Mount a volume at `routes` and keep it. It holds the routes and, in `acme.json`, the certificates. `Proxy::directory` names the same folder. With `metrics`, Traefik counts requests per route.

`docker::Container` reaches a Traefik that runs in a container. Its ID can be a name. For backends on a network of the proxy, `Container::endpoint` gives a name that follows the container through restarts.

Implement `Host` for a Traefik that runs elsewhere. A mistake in it can cut visitors off:
- `write` must replace each file in one step, as Traefik also loads half of a file. `None` removes a file, and an absent one is no error
- To do so, write beside it under a name that does not end in `.toml`, `.yaml` or `.yml`, and rename
- `get` must ask from inside the network of the proxy, as the administration listens on `127.0.0.1` there. It has no password, so do not publish it
- `check` sends each request from that network and returns the answers in the same order, without following redirects
- A body that ends early or a passed timeout is a failed answer in `check`
- `peers` must return every TCP connection of the proxy, also those being opened. A backend you leave out counts as idle
- `resolve` must return addresses as the proxy sees them. By default it asks the local resolver

## [06]-[CERTIFICATES]

HTTPS routes order no certificate, and without one Traefik serves a self-signed one. Point DNS at the proxy, open port 80 to the internet, and call `Proxy::certify` with the name of the resolver, the hostnames and a time limit, for example 15 minutes. Traefik renews the certificates itself.

- If the time ends, `RouteError::Uncertified` holds what the certificate authority said
- To stop waiting, drop the call and run `Proxy::cancel_order` for the same names. After a kill, the next `certify` for them cleans up instead
- Orders go over HTTP, so there are no wildcard certificates
- `Proxy::certificate_expirations` reads expiry dates for names covered in the current certificate store
- `Proxy::account` reads the ACME account with its certificates, and `import_account` gives them to a proxy in a container, which restarts it
- Every entry point answers the authority, so a hostname behind a tunnel can get its certificate before you change its record
- `Resolver` redirects every request on its `http` entry point to HTTPS. Give plain HTTP routes another entry point

## [07]-[TCP_LISTENERS]

`tcp::forward` keeps an address in place while the program behind it restarts, moves to another port or runs under a debugger. It reads nothing of what passes, so WebSockets, gRPC and any other protocol over TCP work.

```rust
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::io;

use tokio::net::TcpListener;
use tokio::sync::watch;
use zirbana_reverse_proxy::tcp::{Upstream, forward};

pub async fn serve(port: u16, backends: impl IntoIterator<Item = SocketAddr>, every: Duration) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let (upstream, current) = watch::channel(Upstream::Awaited);
    let switching = async {
        for backend in backends {
            upstream.send_replace(Upstream::At(backend));
            tokio::time::sleep(every).await;
        }
        upstream.send_replace(Upstream::Gone);
    };
    tokio::select! {
        () = forward([listener], &current, Duration::from_secs(30)) => {}
        () = switching => {}
    }
    Ok(())
}
```

New connections go to the current upstream, and waiting ones move on with it. Open ones stay with the backend they reached and end with it, or when you drop the future.

- `Awaited` holds connections until an upstream comes. So does an address where nothing listens yet, or not any more
- `Gone` ends waiting connections and new ones at once
- After you drop the sender, the last upstream stays. When that is `Awaited`, connections end at once, as nobody can name one any more
- The last argument limits how long a connection waits. Once an address has refused connections for that long, it ends new ones at once until something listens there again
- To serve one port on IPv4 and IPv6, pass a listener for each
