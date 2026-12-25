# [REVERSE_PROXY]

`zirbana-reverse-proxy` runs the routes of a Traefik proxy: it installs them, proves that the proxy loaded them, moves traffic to new backends, restores the previous routes and drains the old backends.

## [01]-[USE]

`traefik::Host` reads and writes files, fetches a URL, lists open connections and reads Traefik's log where the proxy runs. Implement it over a container engine, SSH or the local machine. `write` replaces a file in one step: write beside it under a name that ends in none of `.toml`, `.yaml` and `.yml`, then rename. Traefik loads a half-written file, and an empty one removes its routes.

```rust
use core::net::SocketAddr;
use core::time::Duration;

use nonempty_collections::NEBTreeSet;
use zirbana_reverse_proxy::traefik::{Host, Proxy, Routes};
use zirbana_reverse_proxy::{Listener, Route};

pub async fn release<H: Host>(proxy: &Proxy<H>, backend: SocketAddr) -> Result<(), H::Error> {
    let route = Route {
        host: "orders.example.com",
        path: None,
        listener: Listener::Https { entry_point: "websecure" },
        backends: &NEBTreeSet::new(backend),
        response_timeout: None,
    };
    let (routes, within) = (Routes::new([route])?, Duration::from_secs(30));
    let change = proxy.prepare("orders", &routes, None).await?;
    if let Err(error) = proxy.switch(&change, &routes, within).await {
        proxy.restore(&change, within).await?;
        return Err(error);
    }
    proxy.drain(&change, within).await.map(drop)
}
```

- Start Traefik with `traefik::startup::Startup::arguments`. `Startup::healthcheck` is the command that asks whether it is up
- `prepare` names one file of routes, which changes as a whole. Give hostnames that change independently their own files
- `Switch` records the previous routes and the backends that lose traffic. Store it before `switch`, and pass it to a later `prepare`
- `switch` returns once the proxy serves the new routes alone. Empty `Routes` remove the file
- `RouteError::Unloaded` holds what Traefik said about routes it did not load
- `drain` waits until no retired backend is routed by any file or holds a connection. `Drain` names what is left when the time ends
- `hand_over` joins them: it switches and drains, or restores and drains the new backends
- `Proxy::install` writes any other file of routers, middlewares and services from `traefik::configuration`
- `Routes::with_upstreams` moves every backend to another address and keeps its scheme, path and query
- Connections to a backend are reused and close after one idle second. A request body has no time limit
- Wildcard hosts such as `*.example.com` cover one label. Routes that name a host in full win over them

## [02]-[CERTIFICATES]

Call `Proxy::certify` once DNS points at the proxy. It returns the certificates that cover the hostnames, and orders them from the ACME resolver when none do. Orders repeat at growing distances within the CA's limit on failed validations. `RouteError::Uncertified` holds what the CA said.

`Proxy::certificates` looks once for a certificate that covers every given hostname. `traefik::certificates::Certificate::cover` judges a response of `Administration::certificates_url` at a given time. Each host keeps its spelling and maps to the selected certificate's SHA-256 fingerprint. One missing, ambiguous or unusable selection returns `None` for all hosts.

Traefik ranks matching certificates by their complete sorted names, including common names. An expired exact match can hide a valid wildcard. Different fingerprints for the winning name list leave selection ambiguous.

Readiness requires a matching subject alternative name and a time from `notBefore` through `notAfter`, inclusive. Wildcards cover one label above a suffix with at least 2 labels. For example, `*.example.com` covers `api.example.com` and excludes `example.com` and `v1.api.example.com`.

Use this operation for dynamic certificates in Traefik's default store, as configured by the gateway. The API leaves custom fallback certificates unmarked. With a custom fallback, inspect the TLS handshake to identify the served certificate. Client trust in its chain requires separate verification.
