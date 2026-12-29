# [EDGE]

`zirbana-edge` publishes a server that accepts no connection from the internet. It creates a Cloudflare Tunnel, sends hostnames through it to your server, and sets the cache rules of these hostnames.

You install and run `cloudflared` yourself. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). What a Zirbana deployment does with tunnels is in [routes](../../../docs/design/routes.md#05-tunnels).

Providers implement `Supplier<Tunnel>` to manage tunnels and `TunnelProvider` to issue credentials and report which configuration each connected replica runs.

## [01]-[PUBLISH_A_SERVER]

```toml
[dependencies]
secrecy = "0.10"
url = "2"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["cloudflare"] }
zirbana-dns = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["cloudflare"] }
zirbana-edge = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function publishes a local server, for example `http://localhost:3000`, at `www.example.com`.

```rust
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use secrecy::ExposeSecret;
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Lookup, Refusal, Scope, Supplier};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{Publication, ZoneClient};
use zirbana_edge::{Connector, Tunnel, Tunnels, serve};

pub async fn publish(token: &str, owner: Uuid, origin: Url) -> Result<Publication, Box<dyn Error>> {
    let account = Account { client: Client::connect(token)?, id: None };
    let tunnels = Tunnels::open(account.clone()).await?;
    let supplier: &dyn Supplier<Tunnel> = &tunnels;
    let tunnel = match supplier.read(Lookup::Owner(owner)).await? {
        Some(tunnel) => tunnel,
        None => {
            tunnels.create((), owner).await?;
            supplier.read(Lookup::Owner(owner)).await?.ok_or_else(|| tunnels.provider().refuse(owner, Refusal::Absent))?
        }
    };
    let held = supplier.record(&tunnel, Some(owner)).await?;
    let routes = BTreeMap::from([("www.example.com".to_owned(), Some(origin))]);
    let run = async |connector: Connector| -> Result<(), Box<dyn Error>> {
        let environment = connector.environment.iter().map(|(name, value)| (name, value.expose_secret()));
        Command::new(connector.program).args(&connector.arguments).envs(environment).spawn()?;
        Ok(())
    };
    let hostname = serve(&tunnels, &held, &routes, Duration::from_mins(2), run).await?;

    let zones = Account { id: held.account, ..account };
    let zone = ZoneClient::open(Arc::new(zones), "example.com", None).await?;
    let record = RecordSet::parse("www.example.com", "CNAME", Ttl::Automatic, [hostname.as_str()])?.proxied()?;
    let plan = zone.plan(&Publication::new(zone.zone().clone(), owner, vec![record]), false).await?;
    Ok(zone.settle(&plan, Duration::from_mins(5)).await?)
}
```

Create `owner` once and keep it, as the tunnel is found by it. After an interruption, call `publish` again, and it continues with the same tunnel.

Each run starts another connector, so in your own program let `run` leave a running one alone. Store the returned `Publication`, which you need to change or delete the record with [`zirbana-dns`](../dns/README.md).

Your token needs `Cloudflare Tunnel Edit` for the account, `Zone Read` and `DNS Edit` for the zone, `Cache Rules Edit` if you set cache rules, and `SSL and Certificates Read` if you check deeper hostnames. If it lists more than one account, `Tunnels::open` refuses it, unless `Account` states the ID. Zone and tunnel must be in one account, and the record must be proxied.

Cloudflare holds the certificate for visitors. Its free one covers the zone and one label below, such as `www.example.com`. Deeper names need a certificate you order or upload at Cloudflare, or visitors get a TLS error. Total TLS [orders none for a tunnel](https://developers.cloudflare.com/ssl/edge-certificates/additional-options/total-tls/#limitations). `check_certificate` looks for an active certificate in the zone’s certificate packs and uploaded certificates and refuses a hostname that none covers.

## [02]-[CONNECTOR]

`Connector` names the program and gives its arguments and environment. Cloudflare uses `cloudflared`. Run it where it reaches your server. In a container, `localhost` is that container. It needs outgoing port 7844 over UDP or TCP.

- Keep `TUNNEL_TOKEN` secret. It does not expire, and whoever has it can receive the requests of your visitors
- While no connector runs, visitors get an error page. Start it under a service manager that restarts it
- Run a second one on another machine if the hostname must survive the loss of the first

`serve` gets the connector credentials before changing any route. One deadline covers the change, startup and confirmation by every connected replica. A replica waiting to reconnect cannot confirm a route. During confirmation, `serve` only reads. If another writer changes the tunnel, the new configuration must still serve the requested routes. On timeout, the error includes the last pending connector or read failure when available. Cloudflare can finish a submitted update after a timeout, and a started connector can keep running. Call `serve` with the same owner to reuse the connector.

## [03]-[ROUTES]

Routes lead from a hostname to a scheme, host and port. `*.example.com` is possible, and a route with the full hostname wins over it.

`serve` and `change` accept one change per hostname. Case and a final dot make no difference. `None` withdraws all rules for that hostname that cover every path, including those hidden behind a wildcard. Path-specific rules stay. Withdraw DNS first because the next matching rule can send visitors elsewhere.

`Tunnel.routes` lists the effective origins for all paths. `Tunnel.shadowed` names hostnames whose rule follows a broader match. A locally configured tunnel reports `None` for `routes`.

If processes change one tunnel at the same moment, the later one can remove what the earlier one wrote. It then fails and says so, although its own change is in place. Send the other change again.

To remove a tunnel, delete its DNS records, stop the connector and call `remove`.

## [04]-[CACHE_RULES]

By default Cloudflare caches files by extension, and no HTML or JSON. `CacheRules::respect_origin` lets your server decide for a whole hostname: Cloudflare caches what `Cache-Control` permits, and nothing without that header.

Every visitor can get a cached response. Send personal ones with `private` or `no-store`, or one visitor sees the data of another.

Rules of others stay, but this rule is placed after them and wins for its hostname. The next call restores it if somebody edited it. `withdraw` deletes it. Your Cloudflare plan limits the number of rules, so withdraw those of old hostnames.
