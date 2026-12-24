# [DNS]

`zirbana-dns` compares the records a zone should hold with the records it holds, applies the difference with the provider's strongest precondition and proves the result on every authoritative name server. A plan refuses records another owner created or changed.

Providers are features: `aws` (Route 53), `azure` (Azure DNS), `cloudflare`, `digitalocean` and `google` (Cloud DNS). No feature is on by default. `Zones` also holds any other `ZoneProvider`. Without a provider, `zones::External` reads zones and proves propagation over DNS alone.

## [01]-[USE]

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-dns = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use core::time::Duration;

use zirbana_accounts::digitalocean::Client;
use zirbana_dns::DnsError;
use zirbana_dns::propagation::propagation;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zones, digitalocean};

pub async fn point(token: &str) -> Result<bool, DnsError> {
    let zone = Zones::from(digitalocean::Zones { client: Client::connect(token)? }).open("example.com").await?;
    let desired = RecordSet::parse("www.example.com", "A", Ttl::Seconds(300), ["203.0.113.7"])?;
    let plan = zone.plan("my-company", &[], &[desired.clone()], false).await?;
    zone.apply(&plan).await?;
    Ok(propagation(zone.zone(), &desired, Duration::from_mins(1)).await?.is_published())
}
```

## [02]-[ZONES]

`Zones` selects a provider, its account and its place. `read` returns the zone or its absence, `create` makes a public zone, and `open` returns a `ZoneClient` for its records.

`create` takes a request ID. Route 53, Azure DNS and Cloud DNS keep it with the zone, so the same ID returns the zone after a lost reply. Cloudflare and DigitalOcean keep none. There, `create` refuses a domain that already has a zone, and `open` uses it.

## [03]-[RECORDS]

- `ZoneClient::plan` takes the owner, the record sets last applied and the desired ones
- Pass `resumed` when an earlier apply may have reached the provider
- `RecordSet::parse` reads values as a zone file writes them, and `new` takes the record data of `hickory-resolver`
- `RecordSet::addresses` splits IP addresses by family
- Each set needs values of one type. Duplicate values count once. A CNAME has one target
- `proxied` selects automatic TTL for A, AAAA and CNAME records. `with_ttl` refuses explicit seconds on a proxied set
- JSON stores owner and target names in ASCII. Existing Unicode names that Hickory can parse remain readable
- `RecordPlan::is_conditional` states whether the provider applies the plan under a condition or after a read
- `ZoneClient::apply` returns the operations `status` follows, where the provider finishes a change later
- `DnsError::Partial` counts the requests made before a failure, `Stale` asks for a new plan and `Refused` names a record another owner holds
- `present_challenge` and `clean_up_challenge` add and remove one TXT value beside others of its name, as ACME needs

## [04]-[PROPAGATION]

`propagation` finds the delegation at the parent zone and asks every name server on each of its addresses. `is_published` and `is_withdrawn` judge the answers. `ZoneClient::private_resolution` asks a given resolver about a private zone.
