# [EDGE]

`zirbana-edge` manages what stands between visitors and an origin: tunnels that publish a private origin and cache rules of a hostname. A tunnel's account comes from its own token.

`Tunnel<Id>`, `Status` and `CacheRule` describe observations independently of a provider. Enable `cloudflare` for Cloudflare Tunnel and cache rule clients.

## [01]-[USE]

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["cloudflare"] }
zirbana-edge = { version = "0.0.0", features = ["cloudflare"] }
```

```rust
use std::collections::BTreeMap;

use url::Url;
use zirbana_accounts::ProviderError;
use zirbana_accounts::cloudflare::Client;
use zirbana_edge::cloudflare::Tunnels;

pub async fn publish(token: &str, origin: Url) -> Result<String, ProviderError> {
    let tunnels = Tunnels::connect(Client::connect(token)?).await?;
    let tunnel = match tunnels.find("web").await? {
        Some(tunnel) => tunnel,
        None => tunnels.create("web").await?,
    };
    tunnels.update(tunnel.id, &BTreeMap::from([("www.example.com".to_owned(), origin)])).await?;
    Ok(tunnel.hostname)
}
```

`Tunnels::connect` finds the one account the token reaches and refuses a token reaching more. `Tunnels::new` takes the account ID.

Point a proxied CNAME record of the same account at `Tunnel::hostname`, and run the connector with `Tunnels::token`. `update` adds or replaces the origins it is given and keeps every other route. `Tunnels::withdraw` removes hostnames. Withdraw a hostname after its DNS record.

`CacheRules::respect_origin` caches what the origin's headers permit for one hostname and `delete` removes that rule. Both refuse a rule another owner wrote for the hostname.
