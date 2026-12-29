# [REVERSE_PROXY]

`zirbana-reverse-proxy` switches traffic between backends on a running Traefik proxy. It waits for Traefik to load new routes, reports remaining connections and attempts to restore previous routes after a failed switch.

It starts neither Traefik nor your backends, and sends no request through a route to test it. [Handover](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with it.

## [01]-[MOVE_TRAFFIC]

```toml
[dependencies]
async-trait = "0.1"
nonempty-collections = "1"
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["macros", "process", "rt", "time"] }
zirbana-reverse-proxy = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Build with the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This program moves `orders.example.com` to the address you pass it. Traefik runs in a container `traefik` and reads its routes from the folder `/srv/traefik` of the host.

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
use zirbana_reverse_proxy::traefik::configuration::Routes;
use zirbana_reverse_proxy::traefik::{Administration, Host, Proxy, Route, RouteError, Switch};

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
    let route = Route { host: "orders.example.com", path: None, entry_point: "websecure", terminates_tls: true, backends: &backends, response_timeout: None, health: None };
    let routes = Routes::new([route])?;

    let unfinished = proxy.host.read(CHANGE).await?.map(|held| serde_json::from_slice::<Switch>(&held)).transpose()?;
    let change = proxy.prepare("orders", &routes, &proxy.loaded().await?, unfinished.as_ref()).await?;
    proxy.host.write(CHANGE, Some(&serde_json::to_vec(&change)?)).await?;

    let drain = proxy.hand_over(&change, &routes, Duration::from_secs(30), Duration::from_mins(5)).await?;
    proxy.host.write(CHANGE, None).await?;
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

Wait until the new backend answers before you call `release`, and make sure that Traefik can reach it. Otherwise visitors get 502.

`hand_over` writes `orders.yml`. The example gives Traefik 30 seconds to load it and gives old connections 5 minutes to finish. Each polling phase can finish a final Traefik request after its deadline, with a 30-second timeout on that request.

## [02]-[OLD_BACKENDS]

New requests go to the new backends as soon as Traefik loads the file. Open requests, downloads and WebSockets stay at their old backend for as long as it runs, and stopping it cuts them.

Drains that run out of time are no error. Read the returned `Drain` before you stop anything:
- `connected` names old backends with open connections. A WebSocket can last for hours, so decide how long you wait
- `routed` names backends in use at either end of a drain. Leave them running

Use distinct files and router names for concurrent previews. Serialize changes to one file. When files share a backend, coordinate its removal with all writers. Another writer can start routing to it after a drain returns.

## [03]-[FAILURES]

Store each file's `Switch` before calling `hand_over`. After an interruption, pass it to `prepare` again. Recovery resolves previous names again and retains earlier socket addresses, so a backend can change addresses during a restart.

Before skipping an update, call `proxy.is_current(file, &routes, &proxy.loaded().await?).await?`. It compares both live configuration and saved bytes. Traefik can still serve old routes after a file changes or disappears.

When a hostname changes its entry point, visitors may reach the new one before a failure. To restore the old backends at both entry points, set `Switch::previous` to `previous.with_additional_entry_points(&routes, ["web", "websecure"])`. List only entry points that serve the same audience. Both routers must use entry points from that list and match the same rule. A private route can then share the hostname and path without becoming public during recovery.

`HandOverError` says where traffic goes:

| [INDEX] | [ERROR]      | [TRAFFIC]                             | [NEXT]                                                              |
| :-----: | :----------- | :------------------------------------ | :------------------------------------------------------------------ |
|  [01]   | `Returned`   | Previous backends                     | Read in `drain` whether the new ones can stop                       |
|  [02]   | `Unrestored` | Unknown                               | Stop no backend, repair what `restoring` names, then call `restore` |
|  [03]   | `Unobserved` | New backends, old connections unknown | Run it again, or keep the old ones                                  |

One invalid file in the folder keeps Traefik from loading any change, in other files too. If you call `install` and `drain` yourself, call `restore` after a failed `install`, as its file stays.

## [04]-[ROUTES]

- Files change as a whole, so give each hostname that you release separately its own. Empty `Routes` remove the file
- `/api` matches `/api` and `/api/users` and not `/apis`. Longer paths win, and the backend receives the path unchanged
- `*.example.com` covers one label. A route that names the full host wins over it
- Backends speak plain HTTP. Use sockets or `configuration::Endpoint` for names with a port
- Map each backend to a `Health::http` probe in `Route::health` to let Traefik skip unhealthy backends until they recover
- `Routes::health` returns the probe for a router ID and endpoint, even when backends expect different HTTP statuses
- `LoadedConfiguration::healthy` requires Traefik to load the expected monitored services and report each backend up
- Changing a probe invalidates the old result. Use `serves` on the same observation to check the file revision and routers
- Without `response_timeout`, visitors wait forever for a backend that accepts and never answers. With it they get 504

`Proxy::install` writes other Traefik configurations. Give each backend generation a stable DNS name that follows its restarts. Use `Endpoint::Name` to keep that name in saved routes. For draining, `Host::resolve` must return addresses as Traefik sees them. Override its default lookup when Traefik uses a different DNS resolver.

## [05]-[TRAEFIK]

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

Mount the folder of `Proxy::directory` at `routes`, here `/srv/traefik` at `/routes`, and keep it. It holds the routes and, in `acme.json`, the certificates.

Append `Startup::metrics_arguments` to collect per-router Prometheus counters and latency histograms. `Proxy::metrics` reads them over the administration listener. `Router::identifier` gives the router name of an entry point, host and path.

`Host` gives the library access to the place where Traefik runs. If you write your own, a mistake in it can cut visitors off:
- `write` must replace the file in one step, as Traefik also loads half of a file. Deleting an absent file must succeed
- To do so, write beside it under a name that does not end in `.toml`, `.yaml` or `.yml`, and rename
- `get` must ask from inside the network of the proxy, as the administration listens on `127.0.0.1` there. It has no password, so do not publish it
- `peers` must return every TCP connection of the proxy, also those being opened. A backend you leave out counts as drained
- `resolve` uses the local resolver by default. Override it when the proxy reaches backends by names that resolve only in its own network

## [06]-[CERTIFICATES]

HTTPS routes order no certificate, and without one Traefik serves a self-signed one. Point DNS at the proxy, open port 80 to the internet, and call `Proxy::certify` with the name of the resolver, the hostnames and a time limit, for example 15 minutes. Traefik renews the certificates itself.

- If the time ends, `RouteError::Uncertified` holds what the certificate authority said
- When your program is killed during an order, its file stays until the next `certify` for the same names
- Orders go over HTTP, so there are no wildcard certificates
- `Proxy::certificate_expirations` reads expiry dates for names covered in the current certificate store
- Every entry point answers the authority, so a hostname behind a tunnel can get its certificate before you change its record
- `Resolver` redirects every request on its `http` entry point to HTTPS. Give plain HTTP routes another entry point
