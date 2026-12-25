# [DNS]

`zirbana-dns` manages public zones and their records. It publishes a set of records, follows the provider's change and proves the answer on every authoritative name server.

Providers are features: `aws` (Route 53), `azure` (Azure DNS), `cloudflare`, `digitalocean` and `google` (Cloud DNS). No feature is on by default. A feature implements `ZoneProvider` for the account type of `zirbana-accounts`, and `cloudflare` for `cloudflare::Zones`. Implement it for a type of your own to add another provider. `ZoneClient::external` proves propagation for a zone whose records are managed elsewhere.

## [01]-[USE]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-dns = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use core::time::Duration;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, ZoneClient};

pub async fn point(token: &str, owner: Uuid) -> Result<(), DnsError> {
    let team = Arc::new(Team::new(Client::connect(token)?, None));
    let zone = ZoneClient::open(team, "example.com", None).await?;
    let desired = vec![RecordSet::parse("www.example.com", "A", Ttl::Seconds(300), ["203.0.113.7"])?];
    let publication = Publication::new(zone.zone().clone(), owner, desired);
    zone.settle(&publication, false, Duration::from_mins(5)).await
}
```

## [02]-[ZONES]

- `ZoneProvider` is a `Supplier<Zone>` of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `create`, `adopt` and `remove`
- `create` returns the zone the same owner already made, and refuses a domain that has another zone
- Cloudflare and DigitalOcean record no owner. Record the zone yourself after `create`
- `ZoneClient::open` finds the public zone serving a domain, or the one with the given ID. On Cloudflare a zone found by domain has a full setup
- `Zone::delegation` returns the `NS` records its parent zone needs, and `Zone::is_delegated` tells whether the parent points at it
- `remove` refuses a zone its parent still delegates to, and one with records other than its own `NS` and `SOA`
- `zones::made` and `zones::unused` hold the rules for creating and removing, for a provider of your own

## [03]-[PUBLICATION]

`Publication` holds the zone, the owner, the record sets last published, the desired ones and what resolvers may still hold from earlier ones. Store it before the first call.

- `Publication::new` states the first one, and `next` the one after it. Empty `desired` withdraws the records
- `cached_until` tells until when a resolver may answer with a replaced address. A TTL you lowered today counts at its old length
- `publish` applies the difference and returns the provider's operations. Pass `resumed` when an earlier call may have reached the provider
- `confirm` follows those operations, then asks every delegated name server for the new records and the absence of the old ones
- Absence is also proven where a wildcard answers for the deleted name
- `settle` repeats both until they agree or the time ends. `DnsError::Unconfirmed` names each server and its answer
- `plan` and `apply` show the changes before sending them. `plan` refuses records another owner created or changed
- `apply` reads the records again after a failure, so a change whose answer was lost succeeds
- `DnsError::Partial` counts the changes in place before a failure and can be resumed, and `Stale` asks for a new plan
- `present_challenge` and `clean_up_challenge` add and remove one TXT value beside others of its name, as ACME needs

## [04]-[RECORDS]

- `RecordSet::parse` reads values as a zone file writes them, and JSON stores them in that form
- Names accept Unicode and are stored and sent in ASCII
- `RecordSet::addresses` splits IP addresses by family
- Each set needs values of one type. Duplicate values count once. A CNAME has one target
- `proxied` selects automatic TTL for A, AAAA and CNAME records. `with_ttl` refuses explicit seconds on a proxied set
- Cloudflare holds the owner as `owning-request=<id>` in the record comment and keeps every other word there

## [05]-[PROPAGATION]

`propagation` finds the delegation at the parent zone once and asks every delegated name server for each set. `is_published` and `is_withdrawn` judge the answers, the TTL included, and printing a `Propagation` names what each server said. `Answer::serves` compares one answer with a set. `ZoneClient::private_resolution` asks a given resolver about a private zone.
