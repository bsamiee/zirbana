# [EDGE]

`zirbana-edge` manages what stands between visitors and an origin: tunnels that publish a private origin and cache rules of a hostname.

`Tunnel`, `Status` and `Connector` describe any provider's tunnel. Enable `cloudflare` for Cloudflare Tunnel and cache rules.

## [01]-[USE]

```toml
[dependencies]
url = "2"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["cloudflare"] }
zirbana-edge = { version = "0.0.0", features = ["cloudflare"] }
```

```rust
use core::time::Duration;
use std::collections::BTreeMap;

use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Lookup, ProviderError, Recorded, Refusal, Supplier};
use zirbana_edge::Connector;
use zirbana_edge::cloudflare::Tunnels;

pub async fn publish(token: &str, owner: Uuid, origin: Url, run: impl AsyncFnOnce(Connector) -> Result<(), ProviderError>) -> Result<String, ProviderError> {
    let tunnels = Tunnels::open(Account { client: Client::connect(token)?, id: None }).await?;
    if tunnels.read(Lookup::Owner(owner)).await?.is_none() {
        tunnels.create((), owner).await?;
    }
    let tunnel = tunnels.read(Lookup::Owner(owner)).await?.ok_or_else(|| tunnels.provider().refuse(owner, Refusal::Absent))?;
    let held = Recorded { identity: tunnel.identity, owner: Some(owner) };
    let routes = BTreeMap::from([("www.example.com".to_owned(), Some(origin))]);
    tunnels.serve(&held, &routes, Duration::from_mins(2), run).await
}
```

`run` starts `cloudflared` with the arguments and environment of the `Connector`. `serve` returns the tunnel's hostname once every connected connector runs these routes, and writes them again if another change replaced them. A failed read does not end the wait. The duration covers the whole call. Then point a proxied CNAME record of the same account at that hostname.

## [02]-[TUNNELS]

`Tunnels` follows the `Supplier` contract of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `adopt`, `change` and `remove`.

- `Tunnels::open` takes a `cloudflare::Account`. Without an ID it finds the one account the token reaches
- Tunnels take their name from the owner, so `Lookup::Owner` finds one after a lost reply
- Routes map a hostname to its origin, and every other route stays. `None` withdraws the hostname. Remove its DNS record first
- New routes go ahead of the first rule that would answer all their requests
- Changes of one process take turns, as Cloudflare replaces the whole configuration. A change that replaced another process's one says so
- Origins hold a scheme, a host and a port. `cloudflared` refuses a configuration whose origin has a path
- `Tunnel::routes` lists the hostnames visitors reach. A rule behind one that matches first is left out
- `Tunnel::routes` is `None` when the connector's machine holds the configuration, and changes refuse such a tunnel
- `remove` closes the connections of the tunnel before deleting it, so an unreachable connector does not block it

## [03]-[CACHE_RULES]

`CacheRules` holds one rule for each hostname and owner in a zone.

- `respect_origin` caches what the origin's `Cache-Control` permits, and nothing without that header. It restores an edited rule
- `withdraw` removes that rule and leaves every other
- Cloudflare applies the last matching rule, so this one moves behind rules with other settings
- Notes in the rule's description stay
