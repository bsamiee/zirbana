# [REVERSE_PROXY]

`zirbana-reverse-proxy` moves the traffic of a running Traefik proxy from old backends to new ones without losing a request. It proves that Traefik loaded the new routes, tells you when the old backends can stop, and returns to the previous routes if the new ones do not load.

[Handover](../../../docs/design/processes.md#03-handover) in a Zirbana project uses it for each new version of an app.

## [01]-[USE]

```toml
[dependencies]
async-trait = "0.1"
nonempty-collections = "1"
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["macros", "process", "rt", "time"] }
zirbana-reverse-proxy = "0.0.0"
```

This program moves `orders.example.com` to the address you pass it. Traefik runs in a container `traefik`, with the folder `/srv/traefik` of the host as its routes.

```rust
use core::error::Error;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::{env, fs, io};

use async_trait::async_trait;
use nonempty_collections::NEBTreeSet;
use tokio::process::Command;
use zirbana_reverse_proxy::traefik::proxy::Switch;
use zirbana_reverse_proxy::traefik::{Administration, Host, Proxy, Routes};
use zirbana_reverse_proxy::{Listener, Route, RouteError};

const CHANGE: &str = "orders.json";

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Route(#[from] RouteError),
}

#[derive(Debug)]
pub struct Container;

impl Container {
    async fn docker(&self, arguments: &[&str]) -> Result<Vec<u8>, Failure> {
        let output = Command::new("docker").args(arguments).output().await?;
        if output.status.success() { Ok(output.stdout) } else { Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()).into()) }
    }
}

#[async_trait]
impl Host for Container {
    type Error = Failure;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Failure> {
        match fs::read(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            held => Ok(Some(held?)),
        }
    }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Failure> {
        let next = format!("{path}.next");
        let written = match contents {
            Some(contents) => fs::write(&next, contents).and_then(|()| fs::rename(&next, path)),
            None => fs::remove_file(path),
        };
        match written {
            Err(error) if contents.is_none() && error.kind() == io::ErrorKind::NotFound => Ok(()),
            written => Ok(written?),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, Failure> { self.docker(&["exec", "traefik", "wget", "-qO", "-", url]).await }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Failure> {
        let table = String::from_utf8_lossy(&self.docker(&["exec", "traefik", "netstat", "-tn"]).await?).into_owned();
        let peers = table.lines().filter(|line| ["ESTABLISHED", "SYN_SENT"].iter().any(|state| line.contains(state))).filter_map(|line| line.split_whitespace().nth(4));
        let peers = peers.map(|peer| peer.trim_start_matches("::ffff:").parse::<SocketAddr>().map_err(io::Error::other));
        Ok(peers.collect::<Result<_, _>>()?)
    }

    async fn log(&self) -> Result<Vec<u8>, Failure> { self.docker(&["logs", "--tail", "1000", "traefik"]).await }
}

pub async fn release(proxy: &Proxy<Container>, backend: SocketAddr) -> Result<BTreeSet<SocketAddr>, Box<dyn Error>> {
    let backends = NEBTreeSet::new(backend);
    let listener = Listener::Https { entry_point: "websecure" };
    let routes = Routes::new([Route { host: "orders.example.com", path: None, listener, backends: &backends, response_timeout: None }])?;

    let unfinished = fs::read(CHANGE).ok().map(|held| serde_json::from_slice::<Switch>(&held)).transpose()?;
    let change = proxy.prepare("orders", &routes, &proxy.loaded().await?, unfinished.as_ref()).await?;
    fs::write(CHANGE, serde_json::to_vec(&change)?)?;

    let drain = proxy.hand_over(&change, &routes, Duration::from_secs(30), Duration::from_mins(5)).await?;
    fs::remove_file(CHANGE)?;
    Ok(change.retired.into_iter().filter(|old| !drain.routed.contains(old) && !drain.connected.contains(old)).collect())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let backend: SocketAddr = env::args().nth(1).ok_or("state the address of the new backend")?.parse()?;
    let administration = Administration { port: NonZero::new(8080).ok_or("a port is above zero")? };
    let proxy = Proxy { host: Container, administration, directory: "/srv/traefik".to_owned() };
    release(&proxy, backend).await?.into_iter().for_each(|old| println!("{old} can stop"));
    Ok(())
}
```

`prepare` notes the previous routes and the backends that lose traffic. `hand_over` writes `orders.toml` into the folder, waits up to 30 seconds until Traefik runs these routes, and then up to 5 minutes until the old backends hold no connection.

Traefik has to be able to reach the backend, and the backend has to answer before you call `release`. The library proves that Traefik runs the routes and sends no request through them.

## [02]-[TRAFFIC]

- New requests go to the new backends as soon as Traefik loads the file. Until then the old ones serve
- Open requests, downloads and WebSockets stay at the backend they started on, for as long as it runs
- Kept connections from Traefik to an old backend close after one idle second
- If a backend refuses connections, visitors get 502. Backends of one route share requests evenly, and one that is down keeps its share
- If a backend accepts and never answers, visitors wait without a limit. With `response_timeout` they get 504 after that time

Drains that run out of time return no error. `Drain::connected` names the old backends that still hold connections, and stopping one cuts them. A WebSocket can last for hours, so decide yourself how long you wait. `Drain::routed` names backends another file still sends requests to. Leave these running.

## [03]-[INTERRUPTIONS]

Store the `Switch` before you call `hand_over` or `switch`, as the program above does. After a crash, pass it to `prepare` again. Without it the new routes look like the previous ones, there is no way back, and nobody knows which old backends still run.

| [INDEX] | [CRASH]                    | [TRAFFIC]    | [NEXT_RUN]                                    |
| :-----: | :------------------------- | :----------- | :-------------------------------------------- |
|  [01]   | Before the file is written | Old backends | Switches and drains                           |
|  [02]   | After it is written        | New backends | Writes the same file, drains the old backends |
|  [03]   | During the drain           | New backends | Drains again                                  |

You can pass another backend in the next run. `previous` stays what it was before the first run, and `retired` holds the backends of both runs.

`HandOverError` says where traffic goes after a failure:
- `Returned`: Traefik did not load the new routes, and the previous ones serve again. `drain` says whether the new backends can stop
- `Unrestored`: the previous routes did not return. Stop no backend, repair what `restoring` names and call `restore` with the stored `Switch`
- `Unobserved`: the new routes serve, but the connections could not be read. Run it again, or keep the old backends

To decide each step yourself, call `switch`, `restore` and `drain`. If `switch` fails, its file stays, so call `restore`. While one file in the folder is invalid, Traefik keeps its whole earlier configuration, and changes to other files have no effect either.

`switch` fails at once if Traefik refuses a route, and holds its reason in `RouteError::Unloaded`. It waits to the end of its time if a file in the folder is invalid, or if another file states the same route.

## [04]-[ROUTES]

Each file changes as a whole. Give hostnames that you release separately their own file. Empty `Routes` remove the file.

- Longer paths win, and `/api` matches `/api` and `/api/users` but not `/apis`. Backends receive the path unchanged
- `*.example.com` covers one label, and routes that name the host in full win over it
- Backends are IP addresses with a port and speak plain HTTP
- Request bodies have no time limit
- Routes that repeat host, path and entry point in one file are refused

`Proxy::install` writes any other file of routers, services and middlewares from `traefik::configuration`. Servers that you state there by name are not drained, as connections show addresses alone.

## [05]-[PROXY]

Start Traefik with the arguments of `Startup`. The tests of this package run on Traefik 3.8.3.

```rust
use core::num::NonZero;
use core::time::Duration;

use zirbana_reverse_proxy::traefik::Administration;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};

pub fn arguments(administration: NonZero<u16>) -> Vec<String> {
    let entry_point = |name, port| EntryPoint { name, port, sanitizes_path: true, read_timeout: Some(Duration::from_mins(1)) };
    let entry_points = [entry_point("web", 80), entry_point("websecure", 443)];
    let resolver = Resolver { name: "public", email: "ops@example.com", directory: None, http: "web", https: "websecure" };
    let startup = Startup { administration: Administration { port: administration }, routes: "/routes", entry_points: &entry_points, ping: None, resolver: Some(resolver) };
    startup.arguments().collect()
}
```

Mount the folder of `directory` at `routes`, here `/srv/traefik` at `/routes`, and keep it. It holds the routes, which Traefik loads again when it restarts, and the certificates in `acme.json`.

`Host` gives the library access to the proxy. Implement it for the place where Traefik runs:
- `write` replaces the file in one step, as Traefik also loads half of a file, and an empty one removes its routes
- Write beside it under a name that does not end in `.toml`, `.yaml` or `.yml`, and rename. Deleting an absent file succeeds
- `get` asks from inside the network of the proxy, as its administration listens on `127.0.0.1` there and has no password
- `peers` returns every TCP connection of the proxy that stands or is being opened. An address you leave out counts as drained
- Each answer has 30 seconds, however short your wait is, so a wait can end that much later. The library asks again after a lost answer while time is left

## [06]-[CERTIFICATES]

HTTPS routes order no certificate. Without one, Traefik serves a self-signed certificate of its own. Point DNS at the proxy, open port 80 to the internet and call `Proxy::certify` with the name of the resolver, the hostnames and a time limit. It returns at once if valid certificates cover all of them.

Otherwise it orders them and repeats a failed order after 20 seconds at least and 12 minutes at most, to stay within the limits of the certificate authority. When the time ends, `RouteError::Uncertified` holds what the authority said. 15 minutes leave time for four orders. Traefik renews the certificates itself.

- `Resolver` redirects every request on its `http` entry point to HTTPS. Give plain HTTP routes another entry point
- Orders are proven over HTTP, which gives no wildcard certificates
- `Proxy::certificates` looks once and returns `None` if one hostname is not covered
- It judges the certificate Traefik serves for the hostname. An expired one of the exact name hides a valid wildcard
- It does not recognize a default certificate you set in Traefik. In that case look at the TLS handshake
