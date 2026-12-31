# [EDGE]

`zirbana-edge` publishes servers that accept no connection from the internet. It creates a Cloudflare Tunnel, sends hostnames through it to your servers, and lets hosts join and leave while visitors go on. It also sets the cache rules of these hostnames.

You install and run `cloudflared` yourself. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml). What a Zirbana deployment does with tunnels is in [routes](../../../docs/design/routes.md#05-tunnels).

## [01]-[PUBLISH_A_SERVER]

```toml
[dependencies]
reqwest = "0.13"
secrecy = "0.10"
url = "2"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-edge = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

This function serves `www.example.com` from a server on this machine, for example `http://localhost:3000`. It returns the name your DNS record has to point at and the ID of the connector.

```rust
#![feature(default_field_values)]

use core::cell::RefCell;
use core::error::Error;
use core::time::Duration;
use std::process::Command;

use secrecy::ExposeSecret;
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::Supplier;
use zirbana_edge::{Routes, RunParameters, Tunnel, Tunnels};

pub async fn publish(token: &str, owner: Uuid, origin: Url) -> Result<(String, Uuid), Box<dyn Error>> {
    let within = Duration::from_mins(2);
    let tunnels = Tunnels::open(Account { client: Client::connect(token)?, id: None }).await?;
    let supplier: &dyn Supplier<Tunnel> = &tunnels;
    let routes = Routes::new([("www.example.com", Some(origin))])?;
    let (tunnel, _) = supplier.order(&(), owner, None, &[routes], within).await?;

    let connector = tunnels.connector(&tunnel, RunParameters { .. }).await?;
    let environment = connector.environment.iter().map(|(name, value)| (name, value.expose_secret()));
    let process = RefCell::new(Command::new(connector.program).args(&connector.arguments).envs(environment).spawn()?);

    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?;
    let ask = async |path: &'static str| -> Result<Option<Vec<u8>>, Box<dyn Error>> {
        match http.get(format!("http://{}{path}", connector.metrics)).send().await {
            Err(error) if error.is_connect() => process.borrow_mut().try_wait()?.map_or(Ok(None), |status| Err(format!("the connector ended with {status}").into())),
            answer => Ok(Some(answer?.bytes().await?.into())),
        }
    };
    let id = tunnels.confirm(&tunnel, &routes, ask, within).await?;
    Ok((Tunnel::hostname(&tunnel.identity.id), id))
}
```

Create `owner` once and keep it, as the tunnel is found by it. After an interruption, call `publish` again, and it continues with the same tunnel. Each run starts another connector, so in your own program leave a running one alone.

Then point a proxied `CNAME` for `www.example.com` at the returned name, for example with [`zirbana-dns`](../dns/README.md). Zone and tunnel must be in one account.

### [01.1]-[PERMISSIONS]

| [INDEX] | [PERMISSION]                                  | [SCOPE] | [NEEDED_FOR]                                 |
| :-----: | :-------------------------------------------- | :------ | :------------------------------------------- |
|  [01]   | `Cloudflare One Connector: cloudflared Write` | Account | Tunnels, their routes, connectors and tokens |
|  [02]   | `Zone Read` and `DNS Write`                   | Zone    | DNS record                                   |
|  [03]   | `Cache Settings Write`                        | Zone    | Cache rules                                  |
|  [04]   | `SSL and Certificates Read`                   | Zone    | `Zone::check_certificate`, for deeper names  |

These are the names in Cloudflare's API. The dashboard says `Edit` for `Write` and `Cache Rules` for `Cache Settings`. If the token lists more than one account, `Tunnels::open` refuses it unless `Account` states the ID.

## [02]-[SEVERAL_HOSTS]

One tunnel leads visitors to up to 25 connectors with the same routes. Cloudflare sends each request to the closest one and tries another when a connection fails. It offers no weights. Every host needs its server at the address in the routes, such as `http://proxy:8080` in a container network of its own.

### [02.1]-[JOIN]

1. Start the server on the new host
2. Publish the routes once for all hosts, with `Supplier::settle` or `Supplier::change`
3. Run what `Tunnels::connector` describes
4. Call `Tunnels::confirm`. It returns the ID of this connector once it runs the current routes and Cloudflare counts it as connected

Keep `TUNNEL_TOKEN` secret. It does not expire, and whoever has it can receive the requests of your visitors.

`confirm` looks at this one connector. Others can be stopped, unreachable or behind. It asks the connector for `/ready`, `/config` and `/ready` again through your closure, as only you know how to reach the address in `RunParameters::metrics`. Both `/ready` have to name the same ID, or a restart lay between the answers and `confirm` asks again. Return the body whatever the status is, and `None` while nothing listens there yet. An error ends `confirm` at once, so return one when the connector is gone. Give each request a time limit.

When the tunnel no longer has the routes, `confirm` ends at once with `Refusal::State`. Publish them again, as another writer replaced them.

`cloudflared` needs outgoing port 7844 over UDP or TCP. In a container, `localhost` is that container. `Connector::healthcheck` is a command that succeeds while the connector has a connection. It works in the image of `cloudflared`, which has no shell.

### [02.2]-[LEAVE]

Send `SIGTERM` once and wait for the process to end. The connector takes no new requests from then on, and visitors reach the others. Open requests have `RunParameters::grace_period` to end, 30 seconds by default. With more than 3 minutes, `cloudflared` refuses to start. Without open requests it ends within seconds.

Give whoever stops it at least `Connector::stop_timeout` before the kill. Docker waits 10 seconds unless the container states a `StopTimeout`, systemd reads `TimeoutStopSec`, and Kubernetes `terminationGracePeriodSeconds`. A second signal ends the open requests.

### [02.3]-[LOST_HOSTS]

When a host dies, visitors reach the others, and you have nothing to call. A host you cannot reach may still serve them. Keep it out like this:
1. Call `Tunnels::rotate_token`. The former token opens no connection any more. Connectors that are connected stay
2. Replace the connector on each other host in turn: run what `Tunnels::connector` describes now, and wait for `confirm`
3. Call `Tunnels::disconnect` with the ID of the lost connector

Do step 2 without a pause, as a connector that loses its connections before its turn cannot come back. `disconnect` needs no answer from the lost host and leaves the others connected. It succeeds when the connector or the tunnel is already gone. Without a new token, a disconnected connector that still runs [connects again by itself](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/remote-tunnel-permissions/#disconnect-replicas).

`cloudflared` draws a new ID at each start, so the one from `confirm` holds until the next restart. `Tunnels::replicas` lists the connectors Cloudflare counts, with the public addresses they connect from. Only Cloudflare knows who gets visitors: the `/ready` of a disconnected connector goes on claiming its connections for a while. That is why `confirm` asks both sides.

## [03]-[ROUTES]

Routes lead from a hostname to a scheme, host and port, or to a `unix:` socket. `*.example.com` covers every name below, and a route with the full hostname wins over it. `*` takes every name without a route of its own. Without it, those names get 404.

`Routes` holds one change per hostname and leaves all other rules of the tunnel in place. Case and a final dot make no difference. `None` withdraws all rules for that hostname that cover every path, including those hidden behind a wildcard. Path-specific rules stay. Withdraw DNS first because the next matching rule can send visitors elsewhere.

`Tunnel::routes` lists each hostname with the origin that answers it. When a broader rule stands before its own, that is the origin of the broader one. A route with a `path` leads only the part of a hostname that this pattern matches. Tunnels that are configured where their connector runs have `None`. `Tunnel::origin` gives the origin of a whole hostname, and `Route::overlaps` tells whether a route can take visitors of a hostname.

### [03.1]-[OTHER_WRITERS]

Cloudflare stores the routes of a tunnel as one document and accepts no condition on a write. Changes through one `Client` and its clones wait for each other. When programs write at the same moment, the later one can replace the change of the earlier one:
- Later writers get an unconfirmed `Refusal::State`. Their own routes are in place
- Earlier writers get `Refusal::State` from their next `confirm`, and have to publish their routes again

Give each program that writes routes a tunnel of its own, and put routes that belong together into one `Routes`. With a single route for `*` and a proxy behind it, the tunnel changes once. The proxy and the DNS records then decide which hostnames are served.

To remove a tunnel, delete its DNS records, stop the connectors and call `Supplier::remove`.

## [04]-[VISITORS]

`cloudflared` connects to your server itself, so the peer address is that of the connector. These headers describe the visitor:

| [INDEX] | [HEADER]            | [CONTENT]                                                                     |
| :-----: | :------------------ | :---------------------------------------------------------------------------- |
|  [01]   | `CF-Connecting-IP`  | Address of the visitor. Cloudflare replaces what the visitor sent             |
|  [02]   | `X-Forwarded-For`   | Address of the visitor, after the entries the visitor sent                    |
|  [03]   | `X-Forwarded-Proto` | `http` or `https`, as the visitor used it. Cloudflare replaces what they sent |
|  [04]   | `Host`              | Requested hostname, which picks the route in the proxy                        |

Set up the proxy behind the connector like this:
- Trust these headers from the address of the connector alone, and let nobody else reach that port. Others could state any address
- Pass `CF-Connecting-IP` on unchanged. In `X-Forwarded-For`, only the last entry is from Cloudflare
- Keep `X-Forwarded-Proto`. If the proxy replaces it with `http`, an app that redirects to HTTPS redirects without end

[Request headers](https://developers.cloudflare.com/fundamentals/reference/http-headers/)

## [05]-[ZONES]

`Zone` is the Cloudflare zone of your hostnames, stated by a client, its ID and its domain:

```rust
use uuid::Uuid;
use zirbana_accounts::{ProviderError, cloudflare::Client};
use zirbana_edge::Zone;

pub async fn cache(client: Client, zone: String, owner: Uuid) -> Result<(), ProviderError> {
    let zone = Zone { client, id: zone, apex: "example.com".to_owned() };
    zone.check_certificate("v1.api.example.com").await?;
    zone.respect_origin("v1.api.example.com", owner).await
}
```

### [05.1]-[CERTIFICATES]

Cloudflare holds the certificate for visitors. Its free one covers the zone and one label below, such as `www.example.com`. Deeper names need a certificate you order or upload at Cloudflare, or visitors get a TLS error. Total TLS [orders none for a tunnel](https://developers.cloudflare.com/ssl/edge-certificates/additional-options/total-tls/#limitations).

`Zone::check_certificate` looks for an active certificate in the zone’s certificate packs and uploaded certificates and refuses a hostname that none covers.

### [05.2]-[CACHE_RULES]

By default Cloudflare caches files by extension, and no HTML or JSON. `Zone::respect_origin` lets your server decide for a whole hostname: Cloudflare caches what `Cache-Control` permits, and nothing without that header.

Every visitor can get a cached response. Send personal ones with `private` or `no-store`, or one visitor sees the data of another.

Rules of others stay, but this rule is placed after them and wins for its hostname. The next call restores it if somebody edited it. `Zone::withdraw` deletes it. Your Cloudflare plan limits the number of rules, so withdraw those of old hostnames.
