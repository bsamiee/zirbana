# DNS zones and records

`zirbana-dns` compares the records a zone should hold with the records it holds, applies the difference with the provider's strongest precondition and proves the result on every authoritative name server. A plan refuses records another owner created or changed.

Providers are features: `aws` (Route 53), `azure` (Azure DNS), `cloudflare`, `digitalocean` and `google` (Cloud DNS). No feature is on by default. Without a provider the crate reads zones and proves propagation over DNS alone.

## Use

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-dns = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;

use zirbana_accounts::digitalocean::Client;
use zirbana_dns::{DnsError, Name, RecordSet, Ttl, Zones, digitalocean, propagation};

pub async fn point(token: &str, host: Name) -> Result<bool, DnsError> {
    let zones = Zones::Digitalocean(digitalocean::Zones::new(Client::connect(token)?));
    let zone = zones.open("example.com").await?;
    let desired = RecordSet::addresses(host, Ttl::Seconds(300), [IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))])?;
    let plan = zone.plan("my-company", &[], &desired, false).await?;
    zone.apply(&plan).await?;
    Ok(propagation(zone.zone(), &desired[0], Duration::from_secs(60)).await?.is_published())
}
```

## Zones

`Zones` selects a provider, its account and its place. `read` returns the zone or its absence, `create` makes a public zone and recognizes one made by the same request ID after a lost reply, and `open` returns a `ZoneClient` for its records.

## Records

- `ZoneClient::plan` takes the owner, the record sets last applied and the desired ones. Pass `resumed` when an earlier apply may have reached the provider
- `RecordPlan::concurrency` states whether the provider applies the plan under a condition or after a read
- `ZoneClient::apply` returns the provider's change IDs. `DnsError::Partial` holds the changes finished before a failure, `Stale` asks for a new plan and `Conflict` names a record another owner holds
- `present_challenge` and `clean_up_challenge` add and remove one TXT value beside others of its name, as ACME needs

## Propagation

`propagation` and `withdrawal` find the delegation at the parent zone and ask every name server on each of its addresses. `ZoneClient::private_resolution` asks a given resolver about a private zone.
