# [REVERSE_PROXY]

`zirbana-reverse-proxy` runs the routes of a Traefik proxy: it installs them, proves that the proxy loaded them, moves traffic to new backends, restores the previous routes and drains the old backends.

## [01]-[USE]

`traefik::Host` reads and writes files, fetches a URL and lists open connections where the proxy runs. Implement it over a container engine, SSH or the local machine.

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
        listener: Listener::Https { entry_point: "websecure", resolver: "letsencrypt" },
        backends: &NEBTreeSet::new(backend),
        response_timeout: None,
    };
    let (routes, within) = (Routes::new([route])?, Duration::from_secs(30));
    let change = proxy.prepare("orders", &routes).await?;
    if let Err(error) = proxy.switch(&change, &routes, within).await {
        proxy.restore(&change, &routes, within).await?;
        return Err(error);
    }
    proxy.drain(&change, within).await.map(drop)
}
```

- Start Traefik with `traefik::startup::Startup::arguments`, which names its entry points, health endpoint and ACME resolver
- A switch replaces one named file of routes at once. Give hostnames that change independently their own files
- `prepare` records the previous routes of the file and the backends that lose traffic. Store the `Switch` before calling `switch`
- `switch` returns once the proxy serves the new routes and none it replaced. Empty `Routes` remove the file
- `drain` waits until no connection to a retired backend remains, or until the time ends
- `Proxy::install` writes any other file of routers, middlewares and services from `traefik::configuration`
- `Routes::with_upstreams` moves every backend to another address and keeps its scheme, path and query
- Traefik requests a certificate once, as it loads a route. Publish the route's DNS records before `switch`

## [02]-[CERTIFICATE_READINESS]

`Proxy::certificates` waits for a certificate that covers every given hostname. `traefik::certificates::Certificate::cover` judges a response of `Administration::certificates_url` at a given time. Each host keeps its spelling and maps to the selected certificate's SHA-256 fingerprint. One missing, ambiguous or unusable selection returns `None` for all hosts.

Traefik ranks matching certificates by their complete sorted names, including common names. An expired exact match can hide a valid wildcard. Different fingerprints for the winning name list leave selection ambiguous.

Readiness requires a matching subject alternative name and a time from `notBefore` through `notAfter`, inclusive. Wildcards cover one label above a suffix with at least 2 labels. For example, `*.example.com` covers `api.example.com` and excludes `example.com` and `v1.api.example.com`.

Use this operation for dynamic certificates in Traefik's default store, as configured by the gateway. The API leaves custom fallback certificates unmarked. With a custom fallback, inspect the TLS handshake to identify the served certificate. Client trust in its chain requires separate verification.
