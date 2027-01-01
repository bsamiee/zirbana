# [REVERSE_PROXY]

`zirbana-reverse-proxy` leads visitors and callers to backends. It gives a group of running Traefik proxies the same routes in one step: all of them serve the next routes, or all of them the former ones, also after a crash. On a TCP listener of your own, it [forwards connections](#07-tcp_listeners) to a backend that can change while it serves.

It starts neither Traefik nor your backends. [Handover](../../../docs/design/processes.md#03-handover) describes what a Zirbana deployment does with it.

## [01]-[SWITCH_ROUTES]

```toml
[dependencies]
fs-err = "3"
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-reverse-proxy = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
```

Build with the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). This program takes a version and the address of its backend, and moves `orders.example.com` there at the proxies `traefik-east` and `traefik-west`. Both run as containers and read their routes from the folder `/routes`.

```rust
#![feature(default_field_values)]

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;
use std::{env, io};

use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Namespace, Project};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Tls};
use zirbana_reverse_proxy::traefik::{Backend, Check, Expected, Http, Probe, Proxies, Proxy, Revision, Route, RouteState, Routes};

const STATE: &str = "routes.json";
const HTTPS: EntryPoint<'static> = EntryPoint { name: "websecure", port: 443, tls: Tls::Terminated, .. };

async fn save(states: &BTreeMap<String, RouteState<String>>) -> io::Result<()> { fs_err::write(STATE, serde_json::to_vec(states)?) }

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = env::args().skip(1);
    let (version, address) = arguments.next().zip(arguments.next()).ok_or("state a version and the address of its backend")?;
    let earlier = match fs_err::read(STATE) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        saved => serde_json::from_slice(&saved?)?,
    };
    let project = Project::new(Namespace::new("orders"), "production");
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?.project(&project, NonZero::<usize>::MIN);
    let proxies = ["traefik-east", "traefik-west"].map(|id| {
        let host = Container { docker: docker.clone(), id: id.to_owned() };
        (id.to_owned(), Proxy { host, directory: "/routes".to_owned(), .. })
    });
    let proxies = Proxies { members: proxies.into(), loads_within: Duration::from_secs(30), .. };

    let check = Check::Http { path: "/ready".to_owned(), expected: Expected::Success };
    let probe = Probe { check, interval: Duration::from_secs(5), timeout: Duration::from_secs(2) };
    let backend = Backend { endpoint: address.parse()?, probe: Some(probe), .. };
    let revisions = BTreeMap::from([(version.clone(), Revision { backends: [backend].into(), .. })]);
    let http = Http { host: Some("orders.example.com".to_owned()), .. };
    let routes = Routes::new([Route { entry_point: HTTPS.into(), http: Some(http), revisions }])?;

    proxies.switch(|_| BTreeMap::from([("orders".to_owned(), routes.clone())]), &earlier, save).await?;
    println!("{version} serves");
    Ok(())
}
```

Tell `switch` for each proxy which routes stand in which of its files. Here both get the same. Where proxies reach a backend under different addresses, or have different routes, decide by the name you get. One proxy is a group of one.

`switch` works in this order, which `save` can rely on to move something else together with the proxies:
1. Every proxy asks the next backends that have a `Probe`, from its own network. A new backend that does not answer stops the switch
2. `save` gets the state of each file that changes, with `serving` and `next` for every proxy. If it fails, no proxy is touched
3. All proxies get their files, and it waits until each Traefik has loaded them, here for up to 30 seconds
4. `save` gets the state again, with the next routes in `serving` and those before them in `former`

If one proxy fails in step 3, all of them return to the former routes, and `save` gets those alone once they have. Waiting for a proxy ends early once its host was out of reach for 10 seconds, such as one whose Docker stopped. Routes that serve already cost one request to each proxy, and nothing is asked, written or saved. Put what `Proxy::loaded` read of each proxy into `Proxies::loaded` to spare that request too.

## [02]-[STATE]

Store what `save` receives, and pass it to the next call. A `RouteState` holds the routes of each proxy by what they are at this moment:

| [INDEX] | [FIELD]   | [ROUTES]                                             | [BACKENDS]  |
| :-----: | :-------- | :--------------------------------------------------- | :---------- |
|  [01]   | `serving` | Those that visitors reach, or return to              | Have to run |
|  [02]   | `next`    | Those of an open switch, which may serve already     | Have to run |
|  [03]   | `former`  | Those before the last switch, which `restore` brings | Can stop    |

- After an interruption `next` still holds routes, which `RouteState::is_switching` tells. The next `switch` first returns to `serving` and saves that
- `restore` returns to `former`, also after a switch that succeeded. States without it stay as they are, which `RouteState::is_returnable` tells
- Once the former backends are gone, store what `RouteState::settled` returns, as nothing is left to go back to
- `RouteState::is_settled` tells that a state holds neither `next` nor `former`, so `restore` would change nothing
- Files without routes are removed. To take routes out of service, switch to `Routes::default()`
- Proxies that had routes in a file, and get none in it from your next call, lose the file in the same step
- After a restart of a host, `Proxy::install` puts the recorded routes of a proxy back
- Proxies you leave out of the group keep their part of the state, as visitors can still reach them. `RouteState::filter` takes one out

Open requests, downloads and WebSockets stay at the backend they began with, for as long as it runs. Count the connections at the backend before you stop it, for example with `Docker::connections`. `LoadedConfiguration::endpoints` lists the backends that the routes of a proxy still lead to, in all files together, and `unhealthy` those whose last check failed.

Use distinct files and hostnames for concurrent previews, and serialize changes to one file.

## [03]-[FAILURES]

`SwitchError` says where traffic goes. The `kind` of its `failure` sorts it for a caller that decides about a retry.

| [INDEX] | [ERROR]      | [TRAFFIC]                       | [NEXT]                                                                |
| :-----: | :----------- | :------------------------------ | :-------------------------------------------------------------------- |
|  [01]   | `Refused`    | Former routes, nothing changed  | Repair what the failure names                                         |
|  [02]   | `Returned`   | Former routes at every proxy    | Backends of the next routes can stop, unless `unsaved` holds an error |
|  [03]   | `Unrestored` | Either, at the proxies it names | Stop no backend. Repair them, or take them out of the state           |
|  [04]   | `Unsaved`    | Next routes at every proxy      | Repair the storage and call `switch` again                            |

`Failure::Proxies` holds the error of each proxy by its name. Those that `Unrestored::restoring` leaves out serve the former routes again. Proxies that give no answer may serve either, and the stored state keeps both. A group without such a proxy gets `RouteError::LeftOut` for it, until `RouteState::filter` takes it out.

In containers, `Proxies::outages` says which proxies a failure leaves out of service, and why. An `Err` there means that nobody can tell, as the Docker of that proxy gives no answer. The map leaves out those that answer within `loads_within`, as only their routes were refused or a call was cut off. One that answers and does not load a file stays in it.

One invalid file in the folder keeps Traefik from loading any change, in other files too. The error quotes what Traefik logged about it.

When a hostname changes its entry point, or a new Traefik has other entry points, visitors may no longer arrive where the former routes stand. Name the entry points that serve the same audience in `Proxies::interchangeable`. On the way back, former routes among them also answer where the next ones would have, and leave entry points that this Traefik does not have. A private route can share the hostname and path without becoming public.

## [04]-[ROUTES]

- Files change as a whole, so give each hostname that you release separately its own
- Routes can move from one file to another within one `switch`. The file that takes them is written first, so they are served all along
- `/api` matches `/api` and `/api/users` and not `/apis`. Longer paths win, and the backend receives the path unchanged
- `*.example.com` covers one label. A route that names the full host wins over it, and one without a host matches every host
- `Http::methods` narrows a route to some HTTP methods. It wins over the same route without them and loses to a longer path
- `Http::request_headers` sets headers on what the backend receives, and takes off those with the value `None`
- Without `Http::response_timeout`, visitors wait forever for a backend that accepts and never answers. With it they get 504
- Routes without `http` pass every connection of an entry point on as it is, so give each an entry point of its own

### [04.1]-[REVISIONS]

Routes divide their requests between revisions by `weight`, and each revision divides its part evenly between its backends. Name revisions by any text without `@`. Without a backend in any of them, visitors get 503 and the route stays. TCP connections are then closed.

`LoadedConfiguration::revisions` says which revisions a route leads to now.

### [04.2]-[BACKENDS]

Name a backend by socket or, with `Endpoint::Name`, by any name the proxy can resolve. Set `protocol` to `Http2` for one that speaks HTTP/2 without TLS, as gRPC servers do.

| [INDEX] | [CHECK]             | [A_BACKEND_IS_UP_WITH]                                                        |
| :-----: | :------------------ | :---------------------------------------------------------------------------- |
|  [01]   | `Check::Http`       | Status that `expected` accepts, on `path`                                     |
|  [02]   | `Check::Grpc`       | `SERVING` for the whole server and for `service`, by the gRPC health protocol |
|  [03]   | `Check::Connection` | Connection that opens                                                         |

- After the switch, Traefik repeats the checks of an HTTP route, except `Check::Connection`. A backend with that one counts as up from then on
- For a route without `http` it repeats a connection, whichever check you name
- `Expected::Answer` also accepts a 4xx, except 408 and 429, and holds the backend to that status from then on
- Traefik repeats each check every `interval` and skips a backend that fails until it recovers
- By gRPC, Traefik asks for the whole server alone. `service` counts at the switch and not afterwards
- When a revision has no backend up, its part goes to the others, provided every backend of the route has a probe

Traefik waits for a connection to a backend as long as the longest `timeout` among the probes of its route, and 30 seconds without one. When an HTTP route has more than one backend, a request that Traefik could not deliver goes to the next one. So a backend that is gone costs no visitor an answer, and none gets a request twice. TCP connections have no second try, and informational answers such as 103 stop at these routes.

`switch` treats a backend that does not answer by what it was before:
- New ones stop the switch
- One that serves already keeps its part, so a copy that restarts at that moment gets requests again by itself
- Backends of an app that is down can leave. The last one that still answers cannot, unless you give the route no backend at all
- Routes that are new, also one that comes to another entry point, need a backend that answers
- Those that leave are asked only where no other one answers, so a switch away from a copy that is gone waits for nobody

After each change of a file, Traefik takes every backend of every file for up until the first check, one `interval` later. Until then, a backend that accepts connections and fails gets its part. For those that `switch` found silent, the first check comes ten times sooner, and the others keep their interval.

### [04.3]-[METRICS]

Start Traefik with [`Startup::metrics`](#05-traefik) and build with the feature `opentelemetry`. `Proxy::traffic` then reads what Traefik counted, under the names of the OpenTelemetry conventions:

| [INDEX] | [METRIC]                       | [FROM]               | [COUNTS]                                                          |
| :-----: | :----------------------------- | :------------------- | :---------------------------------------------------------------- |
|  [01]   | `route.requests`               | `Traffic::route`     | Everything visitors sent to a route, for all revisions together   |
|  [02]   | `route.errors`                 | `Traffic::route`     | HTTP 5xx answers and gRPC failures of the server among them       |
|  [03]   | `http.server.request.duration` | `Traffic::route`     | How long those requests took                                      |
|  [04]   | `http.client.request.duration` | `Traffic::revisions` | What the backends of each revision answered, from `since` onwards |

- Traefik answers 503 itself while no backend of a route is up. The route counts that and no revision does, so read both
- 502 and 504 count for the revision, also when Traefik wrote them because a backend broke off or gave no answer
- Routes without a request count 0 and have no duration. While `failures` names a part that could not be read, they have neither
- WebSockets and event streams count with the time they stay open. `network.protocol.name` tells them apart from requests
- `Traffic::revisions` has every revision that answered for a route since Traefik started, former ones included
- `Traffic::connections` holds the open connections of each entry point, idle ones included

Traefik misses how most gRPC calls end. Servers send the status in a trailer after the answer, and Traefik counts it only when they send it with the headers, as they do for a call they refuse at once. All other calls have `rpc.system.name` without `rpc.response.status_code`, whether they succeeded, failed on the way or found no backend. Take their errors from the traces of the app.

`Proxy::install` writes files without a way back, for routes that need none, and leaves alone what the configuration you pass says is served already. Routes in [`Startup::routes`](#05-traefik) serve from the first request on, and the next `switch` finds them there. Neither asks a backend, so `Expected::Answer` accepts no 4xx in them.

`Proxy::loaded` reads once what a proxy runs, and `Proxy::answering` waits for a proxy that starts. Both answer with a `LoadedConfiguration`, which has the routes, backends and [certificates](#061-installation) of that moment and the open `entry_points`. Each file holds its routes beside the configuration they become, and Traefik itself computes a digest of the text it loads, so an edit by hand shows as well:
- `routes` gives the routes of a file as they were written
- `serves` says whether Traefik runs exactly these routes. `install` and `switch` write a file again when it does not
- `Proxy::is_installed` compares the file on the disk, which Traefik does not load while another one in the folder is invalid
- `Routes::with_backends_of` prepares declared routes for a comparison with those that serve, whichever backends these have

## [05]-[TRAEFIK]

Start Traefik with the command of `Startup`. The tests of this package run on Traefik 3.8.3.

```rust
#![feature(default_field_values)]

use core::time::Duration;

use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Metrics, Shutdown, Startup, Tls};

const DRAINING: Shutdown = Shutdown { accepts_for: Duration::from_secs(20), .. };
const SECURE: EntryPoint<'static> = EntryPoint { name: "websecure", port: 443, tls: Tls::Terminated, shutdown: DRAINING, .. };
const WEB: EntryPoint<'static> = EntryPoint { name: "web", port: 80, tls: Tls::Redirect { port: 443 }, shutdown: DRAINING, .. };

pub fn command() -> (Vec<String>, Duration) {
    let startup = Startup { directory: "/routes", entry_points: &[WEB, SECURE], metrics: Some(Metrics { .. }), .. };
    (startup.command().into(), startup.stop_timeout())
}
```

Declare each entry point once and use the same value in its routes. Mount a volume at `directory` and keep it, as it holds the routes and certificates. Traefik loads nothing from a folder that appears after its start. Without a volume, name at least one set in `routes`: `files()` has a file for it even while it is empty. `Proxy::directory` names the same folder.

- `Tls::Optional` answers on one port with and without TLS, by the first bytes. On a raw TCP route, clients without TLS then have to speak first
- `Tls::Redirect` sends every request on to HTTPS, at the port visitors use (443 for `-p 443:8443`). Leave it out behind a proxy that ends TLS
- `Metrics` counts requests per route and revision. `bounds` sets the edges of the histograms, by default 19% apart from 1 ms to 64 s
- `routes` and `certificates` serve from the first connection on. `files` gives a path and content for each. Write them before Traefik starts
- These files can hold private keys, so give them the mode `0600`
- `ping` opens a port that answers `/ping` to every network, for the health check of a load balancer. `healthcheck` is the command for Docker's own
- `stop_timeout` says how long a stop can take. Give it to Docker, which otherwise kills Traefik after 10 seconds
- `traefik` is the name of the administration. An entry point of that name is left out, as it would open the administration to everybody

### [05.1]-[CLIENT_IDENTITY]

By default Traefik believes nobody about who the visitor is. Backends get the address and scheme of the connection in `X-Forwarded-For` and `X-Forwarded-Proto`, and what the client wrote there is dropped. Each entry point can trust the proxies in front of it:

```rust
#![feature(default_field_values)]

use core::net::{IpAddr, Ipv4Addr};

use ipnet::IpNet;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};

pub fn behind_a_balancer(balancer: Ipv4Addr) -> Vec<String> {
    let balancers = [IpNet::from(IpAddr::from(balancer))];
    let web = EntryPoint { name: "web", port: 80, forwarded_headers: &balancers, .. };
    Startup { directory: "/routes", entry_points: &[web], .. }.command().into()
}
```

- `forwarded_headers` believes these peers about the address, scheme and port of the visitor, in `X-Forwarded-For`, `-Proto` and `-Port`
- `X-Real-Ip`, `X-Forwarded-Host` and others of that kind go, as balancers pass on what visitors write there
- `TrustedHeaders::Every` keeps those as well, for peers that are programs of your own
- `appends_peer: false` leaves the peer out of `X-Forwarded-For` where an entry point trusts somebody. Backends then see the visitor last
- `requires_proxy` answers 404 to a request in which no trusted peer names the visitor or HTTPS
- Traefik deletes these headers of everybody else first, so `requires_proxy` fits a port that other programs can reach beside the proxy
- `proxy_protocol` reads the visitor's address from the PROXY protocol of layer 4 balancers. `forwarded_headers` then compares that address
- `0.0.0.0/0` and `::/0` trust everybody. That fits an entry point that one known proxy alone can reach, such as a tunnel connector
- `removed_headers` names headers that no request to a route here keeps. Your list replaces the default, `Forwarded`
- `alias_headers` deletes headers such as `X.Forwarded.For`, which many backends read as `X-Forwarded-For`

Traefik passes on every header it does not know. Name those your backends would believe in `removed_headers`, such as `CF-Connecting-IP` where visitors connect directly. For an object store, keep aliases with `AliasHeaders::Keep`, as the names of S3 metadata can have underscores.

### [05.2]-[SHUTDOWN]

On `SIGTERM`, Traefik answers its ping with 503 and still accepts requests for `accepts_for`, so that balancers can notice. Then it closes the entry point, lets open requests finish for `finishes_within` and cuts the rest. The ping answers until the last entry point closes.

### [05.3]-[HOSTS]

`docker::Container` reaches a Traefik that runs in a container. Its ID can be a name. For backends on a network of the proxy, `Container::endpoint` gives a name that follows the container through restarts.

Implement `Host` for a Traefik that runs elsewhere. A mistake in it can cut visitors off:
- `write` must replace each file in one step, as Traefik also loads half of a file. `None` removes a file, and an absent one is no error
- To do so, write beside it under a name that does not end in `.toml`, `.yaml` or `.yml`, and rename
- Give files the mode `0600` and the user Traefik runs as, since they can hold private keys
- `restart_with` stops Traefik, writes these files and starts it again, as a running one writes its own certificates back
- `get` must ask from inside the network of the proxy, as the administration listens on `127.0.0.1` there. It has no password, so do not publish it
- `get` takes a list of addresses and returns their answers one behind the other, as `wget -O -` does. If one of them fails, all do
- `check` sends each request from that network and returns the answers in the same order, without following redirects
- In `check`, a body that ends early or a passed timeout is a failed answer
- `check` asks as the `probe` of each request says: over HTTP/1.1 or HTTP/2, by the gRPC health protocol, or with a connection alone
- `Check::Grpc` asks for the whole server, then for `service`. `SERVING` for both and a connection that opens count as an answer of 200

## [06]-[CERTIFICATES]

HTTPS routes bring no certificate, and without one Traefik serves a self-signed one. Certificates come from these sources, and one proxy can use both for different names:

| [INDEX] | [SOURCE]                | [FOR]                                                                    |
| :-----: | :---------------------- | :----------------------------------------------------------------------- |
|  [01]   | `Startup::certificates` | Certificates issued elsewhere, wildcards, proxies that share one set     |
|  [02]   | `Startup::resolver`     | Single proxy without another program that orders and renews certificates |

Give each name its certificate from one source, as Traefik renews what its resolver holds and serves either one when both have the same names. `LoadedConfiguration::ordered_names` lists the names of the resolver. Names move between both while visitors keep a valid certificate:
- From a file to the resolver, call `certify` and then take the file away. Traefik orders the certificate while the one in the file serves
- From the resolver to a file, let `certificate_changes` forget the names. Traefik loads the file, and stops once if its resolver holds one of them
- `CertificateChanges::stops` says before the installation whether that happens
- Names that leave are forgotten without a file. That also removes orders a killed `certify` left

`certificate_changes` leaves out a certificate that covers any other name the resolver holds or orders. `CertificateChanges::overlapping` has these names.

### [06.1]-[INSTALLATION]

```rust
use core::time::Duration;

use zirbana_reverse_proxy::traefik::{Certificate, CertificateName, Host, Proxy};

pub async fn renew(proxy: &Proxy<impl Host>, pem: &str) -> Result<(), Box<dyn core::error::Error>> {
    let certificate = pem.parse::<Certificate>()?;
    let loaded = proxy.loaded().await?;
    let changes = loaded.certificate_changes([(CertificateName::Named("example.com"), &certificate)], |_| false, |_| false);
    Ok(proxy.install_certificates(&changes, Duration::from_secs(30)).await?)
}
```

`Certificate` reads the chain, leaf first, and its private key from PEM text, and refuses a key of another certificate. `install_certificates` returns once Traefik serves this certificate to new connections. Open connections stay.

- `LoadedConfiguration::certificate_changes` compares what Traefik loaded with the certificates you want
- Its second argument selects the files that leave, and the third the names to take from the resolver
- Each certificate has a file of its own. The same name replaces it, and one that is current costs nothing
- `CertificateName::Default` is the one for clients whose name no other certificate has, and for those that dial an address, as they send no name
- Of certificates with the same names, Traefik serves the first by file name. Take the former away in the call that installs the next
- `LoadedConfiguration::certificate` says which one a hostname gets, and `None` where clients would refuse it
- `LoadedConfiguration::installed_certificates` lists the files with what Traefik loaded from each
- When certificates overlap, Traefik takes the one whose sorted names come last in the alphabet. An exact name wins over `*`

To serve them from the first connection on, state them in [`Startup::certificates`](#05-traefik).

### [06.2]-[ORDERS]

With a `Resolver`, Traefik orders certificates from Let's Encrypt and renews them. Point DNS at the proxy, open port 80 to the internet, and call `Proxy::certify` with the hostname and a time limit, for example 15 minutes.

```rust
#![feature(default_field_values)]

use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup, Tls};

pub fn command() -> Vec<String> {
    let secure = EntryPoint { name: "websecure", port: 443, tls: Tls::Terminated, .. };
    let web = EntryPoint { name: "web", port: 80, tls: Tls::Redirect { port: 443 }, .. };
    let resolver = Resolver { email: "ops@example.com", http: web, .. };
    Startup { directory: "/routes", entry_points: &[secure], resolver: Some(&resolver), .. }.command().into()
}
```

`http` is the entry point behind port 80, where the authority asks for its proof. It starts with the others, so `entry_points` can leave it out.

- `directory` names another ACME authority, and `external_account` holds the key that Google or ZeroSSL gave you
- `profile` asks for a kind of certificate, such as `shortlived` at Let's Encrypt
- `lifetime` says how long its certificates last. Without it, that is 90 days, and 6 with a `profile`
- If the time ends, `RouteError::Uncertified` holds what the certificate authority said
- That error also tells of an order for the hostname that a killed `certify` left and Traefik had not finished
- To stop waiting, drop the call and run `Proxy::cancel_order` for the hostname. After a kill, the next `certify` cleans up instead
- Orders go over HTTP, which proves no wildcard. `certify` refuses one at once
- Entry points without a redirect answer the authority too while an order runs, so a hostname can get its certificate through a tunnel first
- `Proxy::account` reads the ACME account with its certificates. `import_account` moves them to another proxy and restarts it
- Traefik holds a proof for `proof_delay` before the authority asks for it, 2 seconds by default, so a renewal also succeeds while Traefik starts
- For an authority with a private root, set `LEGO_CA_CERTIFICATES` in the environment of Traefik to the path of its certificate

Traefik renews by the `lifetime` you state and does not look at the certificate: 30 days before the end for 90 days, 10 days for 30, and 2 days for 6. With a `lifetime` that is too long, it orders a short certificate anew each day.

Traefik takes the key of an external account as an argument, so whoever can inspect the container can read it.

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
- `Local` names a port of this computer, for a program that listens on `127.0.0.1` or on `::1` alone
- `Gone` ends waiting connections and new ones at once
- After you drop the sender, the last upstream stays. When that is `Awaited`, connections end at once, as nobody can name one any more
- `patience`, the last argument, limits how long a connection waits
- Once an address has refused for as long as `patience`, new connections end at once until something listens there
- To serve one port on IPv4 and IPv6, pass a listener for each
