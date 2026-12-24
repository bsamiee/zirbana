# [REVERSE_PROXY]

`zirbana-reverse-proxy` turns routes into the file a Traefik file provider reads, and proves that a running proxy loaded them.

```rust
use std::net::SocketAddr;

use nonempty_collections::NEBTreeSet;
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::{Listener, Route, RouteError};

fn orders(backend: SocketAddr) -> Result<Vec<u8>, RouteError> {
    let route = Route {
        host: "orders.example.com",
        path: Some("/api"),
        listener: Listener::Https { entry_point: "websecure", resolver: "letsencrypt" },
        backends: &NEBTreeSet::new(backend),
        response_timeout: None,
    };
    Routes::new([route])?.render()
}
```

- Start Traefik with `traefik::startup::Startup::arguments`, which names its entry points and ACME resolver
- Read Traefik's API from inside its own network namespace, where it answers on the loopback address
- Traefik requests a certificate once, as it loads a route. Publish the route's DNS records before writing its file
- `traefik::runtime::LoadedConfiguration` decodes `Administration::configuration_url`. Traffic moves once `Routes::are_loaded` holds
- `Routes::with_upstreams` moves every backend to another address and keeps its scheme, path and query
- `traefik::configuration` holds the file's own types for routers, middlewares and services beyond a route

## [01]-[CERTIFICATE_READINESS]

Pass the full response from `Administration::certificates_url`, DNS host names and an observation time to `traefik::certificates::Certificate::cover`. Each host keeps its spelling and maps to the selected certificate's SHA-256 fingerprint. One missing, ambiguous or unusable selection returns `None` for all hosts.

Traefik ranks matching certificates by their complete sorted names, including common names. An expired exact match can hide a valid wildcard. Different fingerprints for the winning name list leave selection ambiguous.

Readiness requires a matching subject alternative name and a time from `notBefore` through `notAfter`, inclusive. Wildcards cover one label above a suffix with at least 2 labels. For example, `*.example.com` covers `api.example.com` and excludes `example.com` and `v1.api.example.com`.

Use this operation for dynamic certificates in Traefik's default store, as configured by the gateway. The API leaves custom fallback certificates unmarked. With a custom fallback, inspect the TLS handshake to identify the served certificate. Client trust in its chain requires separate verification.
