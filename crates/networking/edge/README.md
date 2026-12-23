# Edge services

`zirbana-edge` manages what stands between visitors and an origin: tunnels that publish a private origin and cache rules of a hostname. Accounts and zones are plain values, so DNS can be hosted anywhere.

Providers are features. `cloudflare` covers Cloudflare Tunnel and cache rules. No feature is on by default.

## Use

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["cloudflare"] }
zirbana-edge = { version = "0.0.0", features = ["cloudflare"] }
```

```rust
use std::collections::BTreeMap;

use url::Url;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::cloudflare::Client;
use zirbana_edge::tunnels::cloudflare::Tunnels;

pub async fn publish(token: &str, account: Uuid, origin: Url) -> Result<String, ProviderError> {
    let tunnels = Tunnels::new(Client::connect(token)?, account);
    let tunnel = match tunnels.find("web").await? {
        Some(tunnel) => tunnel,
        None => tunnels.create("web").await?,
    };
    tunnels.update(tunnel.id, &BTreeMap::from([("www.example.com".to_owned(), origin)])).await?;
    Ok(tunnel.hostname)
}
```

Point a CNAME record at `Tunnel::hostname`, and run the connector with `Tunnels::token`. `update` keeps routes it was not given.

`CacheRules::respect_origin` caches what the origin's headers permit for one hostname and `delete` removes that rule. Both refuse a rule another owner wrote for the hostname.
