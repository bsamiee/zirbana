# [EDGE]

`zirbana-edge` publishes a server that accepts no connection from the internet. It operates a Cloudflare Tunnel, waits until the connector beside your server runs the routes you state, and holds the cache rules of your hostnames.

[Tunnels](../../../docs/design/routes.md#05-tunnels) of a Zirbana project are made with it.

## [01]-[USE]

```toml
[dependencies]
secrecy = "0.10"
url = "2"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["cloudflare"] }
zirbana-dns = { version = "0.0.0", features = ["cloudflare"] }
zirbana-edge = { version = "0.0.0", features = ["cloudflare"] }
```

Publish a local server, for example `http://localhost:3000`, at `www.example.com`.

```rust
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use secrecy::ExposeSecret;
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Lookup, Recorded, Refusal, Scope, Supplier};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::cloudflare::Zones;
use zirbana_dns::{Publication, ZoneClient};
use zirbana_edge::Connector;
use zirbana_edge::cloudflare::Tunnels;

pub async fn publish(token: &str, owner: Uuid, origin: Url) -> Result<Publication, Box<dyn Error>> {
    let client = Client::connect(token)?;
    let tunnels = Tunnels::connect(client.clone()).await?;
    if tunnels.read(Lookup::Owner(owner)).await?.is_none() {
        tunnels.create((), owner).await?;
    }
    let tunnel = tunnels.read(Lookup::Owner(owner)).await?.ok_or_else(|| tunnels.provider().refuse(owner, Refusal::Absent))?;

    let held = Recorded { identity: tunnel.identity, owner: Some(owner) };
    let routes = BTreeMap::from([("www.example.com".to_owned(), Some(origin))]);
    let run = async |connector: Connector| -> Result<(), Box<dyn Error>> {
        let environment = connector.environment.iter().map(|(name, value)| (name, value.expose_secret()));
        Command::new("cloudflared").args(&connector.arguments).envs(environment).spawn()?;
        Ok(())
    };
    let hostname = tunnels.serve(&held, &routes, Duration::from_mins(2), run).await?;

    let zones = Zones { client, account: tunnels.account().await? };
    let zone = ZoneClient::open(Arc::new(zones), "example.com", None).await?;
    let record = RecordSet::parse("www.example.com", "CNAME", Ttl::Automatic, [hostname.as_str()])?.proxied()?;
    let plan = zone.plan(&Publication::new(zone.zone().clone(), owner, vec![record]), false).await?;
    Ok(zone.settle(&plan, Duration::from_mins(5)).await?)
}
```

`owner` is a UUID you create once and keep. The tunnel takes its name from it, so the next run finds the tunnel even if the reply to `create` was lost. After an interruption call `publish` again: routes and record that are in place stay, and the rest follows. Visitors reach the server once the DNS record leads to the tunnel, which is why it comes last.

Each run also starts another connector. Cloudflare spreads visitors over all connectors of a tunnel, so nothing breaks, but let `run` leave a running one alone in your own program. How to store the returned `Publication` and change the record later is in [`zirbana-dns`](../dns/README.md).

## [02]-[CLOUDFLARE]

- Your token needs `Cloudflare Tunnel Edit` for the account, `Cache Rules Edit` for the zone, and what `zirbana-dns` asks for
- `Tunnels::connect` finds the account and refuses a token that reaches more than one. `Tunnels::new` takes the account ID instead
- Zone and tunnel have to be in one account, and the record has to be proxied
- Cloudflare holds the certificate for visitors. Its free one covers the zone and one label below, such as `www.example.com`

## [03]-[CONNECTOR]

`Connector` holds the arguments and environment of `cloudflared`. Run it where it reaches the origin: in a container, `localhost` is that container. It opens connections to Cloudflare on port 7844 over UDP or TCP and needs no open port.

`TUNNEL_TOKEN` is all it needs to know. It loads the routes from Cloudflare with it when it starts, so they survive a restart, and later changes reach it without one. The token does not end, and whoever has it can receive the visitors of your tunnel.

Start `cloudflared` under a service manager that restarts it. While no connector is connected, visitors get an error page of Cloudflare. A second connector on another machine keeps the hostname up when one fails.

`serve` returns once every connected connector runs the routes. A connector that stays behind therefore holds it back, and the error names it. If the time ends, the routes stay written. Call `serve` again.

## [04]-[ROUTES]

Routes lead from a hostname to an origin, which is a scheme, a host and a port. Paths are refused, as the path of the request goes to the origin.

- `serve` and `change` touch only the hostnames you state. Other rules, their options and the settings of the tunnel stay
- `None` withdraws a hostname. Delete its DNS record before that, or visitors get 404
- `*.example.com` is possible, and a route that names the hostname in full wins
- If the tunnel has no rule for all other requests, the first change adds one that answers 404

Cloudflare replaces the whole configuration of a tunnel with each change. Changes of one process take turns. If processes change a tunnel at the same moment, the later one can remove what the earlier one wrote. The later one then fails and says so, although its own change is in place. Send the other change again.

Tunnels configured in a file beside their connector are read, but changes to them are refused.

To remove a tunnel, delete the DNS records, stop the connector and call `remove`. Connections that are left are closed, so a connector you cannot reach does not hold the removal back.

## [05]-[CACHE_RULES]

By default Cloudflare caches by file extension, and no HTML or JSON. `CacheRules::respect_origin` lets the origin decide for one hostname: what its `Cache-Control` permits is cached, and a response without that header is not. Every visitor can get a cached response, so send personal ones with `private` or `no-store`.

It writes one rule for each hostname into the cache rules of the zone, and creates the list if the zone has none.

- It covers every path of the hostname. Rules of others are never changed or deleted
- Cloudflare applies the last rule that matches, so each call moves this one behind later rules with other settings
- If somebody edits or disables the rule, the next call restores it. What you wrote in its description stays
- `withdraw` deletes the rule. Cloudflare limits the number of rules by plan, so withdraw those of old hostnames
- If a call fails, repeat it. Hostname and owner identify the rule, so a repeat does not add a second one
