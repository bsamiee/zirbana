# Reverse proxy configuration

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

- Start Traefik with `traefik::Administration::arguments`. Its API answers on the loopback address of its own network namespace, so read it from inside
- `traefik::runtime::LoadedConfiguration` decodes `Administration::configuration_url`. Traffic moves once `Routes::are_loaded` holds
- `Routes::with_upstreams` moves every backend to another address and keeps its scheme, path and query
- `traefik::configuration` holds the file's own types for routers, middlewares and services beyond a route
- `traefik::certificates::Certificate::cover` takes the answer of `Administration::certificates_url` and names the longest valid certificate for each host
