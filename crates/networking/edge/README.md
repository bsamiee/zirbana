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
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Lookup, ProviderError, Recorded, Refusal, Supplier};
use zirbana_edge::Connector;
use zirbana_edge::cloudflare::Tunnels;

pub async fn publish(token: &str, owner: Uuid, origin: Url, run: impl AsyncFnOnce(Connector) -> Result<(), ProviderError>) -> Result<String, ProviderError> {
    let tunnels = Tunnels::connect(Client::connect(token)?).await?;
    if tunnels.read(Lookup::Owner(owner)).await?.is_none() {
        tunnels.create((), owner).await?;
    }
    let tunnel = tunnels.read(Lookup::Owner(owner)).await?.ok_or_else(|| tunnels.provider().refuse(owner, Refusal::Absent))?;
    let held = Recorded { identity: tunnel.identity, owner: Some(owner) };
    let routes = BTreeMap::from([("www.example.com".to_owned(), Some(origin))]);
    let served = tunnels.serve(&held, &routes, Uuid::new_v4(), run, Duration::from_mins(2)).await?;
    Ok(served.observed.hostname)
}
```

`run` starts `cloudflared` with the arguments and environment of the `Connector`. `serve` returns once a healthy connector serves the tunnel. Then point a proxied CNAME record of the same account at the returned hostname.

## [02]-[TUNNELS]

`Tunnels` follows the `Supplier` contract of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `adopt`, `change` and `remove`.

- `Tunnels::connect` finds the one account the token reaches and refuses a token reaching more. `Tunnels::new` takes the account ID
- Tunnels take their name from the owner, so `Lookup::Owner` finds one after a lost reply
- Routes map a hostname to its origin, and every other route stays. `None` withdraws the hostname. Remove its DNS record first
- `Tunnel::routes` is `None` when the connector's machine holds the configuration, and changes refuse such a tunnel
- `remove` closes the connections of the tunnel before deleting it, so an unreachable connector does not block it

## [03]-[CACHE_RULES]

`CacheRules` is a `Supplier<CacheRule>` over the cache rules of one zone. Its requests and changes name a hostname.

- `CacheRules::respect_origin` caches what the origin's headers permit for a hostname, and restores that rule after someone edited it
- `CacheRules::withdraw` removes that rule
- Rules record their owner in the description. Both operations refuse a hostname another owner's rule matches
