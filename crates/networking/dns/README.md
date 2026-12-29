# [DNS]

`zirbana-dns` changes records of a public DNS zone at Route 53, Azure DNS, Cloudflare, DigitalOcean or Cloud DNS, and waits until every name server of the zone serves the change. It leaves records of others alone and continues an interrupted change.

What a Zirbana deployment does with records is in [routes](../../../docs/design/routes.md#03-dns_records).

## [01]-[PUBLISH_A_RECORD]

```toml
[dependencies]
serde_json = "1"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-dns = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

This function points `www.example.com` at an address, and a later call moves it.

```rust
use core::error::Error;
use core::time::Duration;
use std::fs;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{Publication, ZoneClient};

const FILE: &str = "www.example.com.json";

pub async fn point(token: &str, owner: Uuid, address: &str) -> Result<Publication, Box<dyn Error>> {
    let team = Arc::new(Team::new(Client::connect(token)?, None));
    let zone = ZoneClient::open(team, "example.com", None).await?;
    let desired = vec![RecordSet::parse("www.example.com", "A", Ttl::Seconds(300), [address])?];

    let stored = fs::read(FILE).ok().map(|held| serde_json::from_slice::<Publication>(&held)).transpose()?;
    let resumed = stored.as_ref().is_some_and(|last| last.previous() != last.desired());
    let publication = match stored {
        Some(unfinished) if resumed => unfinished,
        Some(finished) => finished.next(desired),
        None => Publication::new(zone.zone().clone(), owner, desired),
    };
    fs::write(FILE, serde_json::to_vec(&publication)?)?;

    let plan = zone.plan(&publication, resumed).await?;
    let settled = zone.settle(&plan, Duration::from_mins(5)).await?;
    fs::write(FILE, serde_json::to_vec(&settled)?)?;
    Ok(settled)
}
```

Create `owner` once and keep it. `Publication::previous()` returns the records you published last and `desired()` returns the records you want. Store it before you send anything, as the function does. Without it, the package no longer knows which records are yours.

If the program dies or a call fails, call `point` again. It finishes the stored change, and the call after that takes a new address. Call `next` on a finished publication alone, or you lose track of records. An empty `desired` deletes them.

Programs need the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml), a Tokio runtime and outgoing port 53 over UDP and TCP.

## [02]-[PROVIDERS]

Each provider is a feature, and none is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]             | [ZONE_ID]                     | [PERMISSION]                | [CANNOT]               |
| :-----: | :------------- | :-------------------- | :---------------------------- | :-------------------------- | :--------------------- |
|  [01]   | `aws`          | `aws::Account`        | Hosted zone ID                | Route 53 actions below      |                        |
|  [02]   | `azure`        | `azure::Subscription` | Resource ID, or name in group | Role `DNS Zone Contributor` | `HTTPS`, `SVCB`        |
|  [03]   | `cloudflare`   | `cloudflare::Account` | Zone ID                       | `Zone Read`, `DNS Edit`     |                        |
|  [04]   | `digitalocean` | `digitalocean::Team`  | Domain                        | `domain:*`, `account:read`  | `HTTPS`, `SVCB`, `PTR` |
|  [05]   | `google`       | `google::Project`     | Name of the managed zone      | Role `roles/dns.admin`      |                        |

Account types are in [`zirbana-accounts`](../../cloud/accounts/README.md). Without an ID, `cloudflare::Account` covers every zone the token reads. With one, it refuses a zone of another account. Records at Route 53 need `ListHostedZonesByName`, `GetHostedZone`, `ListTagsForResources`, `ListResourceRecordSets`, `ChangeResourceRecordSets` and `GetChange`.

`ZoneClient::open` takes the domain of the zone, not a hostname in it, and the ID if the account has more than one.

`RecordSet::parse` reads `A`, `AAAA`, `CAA`, `CNAME`, `HTTPS`, `MX`, `NS`, `PTR`, `SRV`, `SVCB` and `TXT` values as a zone file writes them. `zone_values` gives each value in that form. DNSSEC records are not supported.

Before an address is known, call `ZoneClient::check_ttl` to find out whether the provider can serve the requested lifetime. DigitalOcean requires at least 30 seconds. Cloudflare accepts `Ttl::Automatic` or 60 to 86,400 seconds. The minimum on Cloudflare Enterprise is 30 seconds. A TTL above 2147483647 seconds is invalid for any provider.

## [03]-[OTHER_RECORDS]

Cloud DNS uses the project’s change quotas. Route 53 and Cloudflare also limit the size of each change. When the records at one name exceed a transaction limit, the client refuses the whole publication before the first write. At Cloudflare, a proxy at one address applies to both address families. A publication that would leave them with different proxy settings is refused.

Records at other names or of other types are never changed. At Cloudflare and DigitalOcean, values of one name and type can have different TTLs, so state a set for each TTL in `previous`.

If your name and type hold a value that `previous` does not state, `plan` refuses, even when it is the value you want. The same happens when somebody edited your record.

Delete such a record at the provider, or state its value and TTL in `previous` to take it over. At Cloudflare and Azure, a record that names another `owner` cannot be taken over.

Pass `resumed` as `true` only if a request for this publication may have been sent. `plan` then takes a record with the value you want as your own. Except at Cloudflare, that can be an equal record of somebody else, which you would later delete.

## [04]-[OLD_ANSWERS]

Cloudflare can answer a `CNAME` with addresses. `settle` then resolves the target and accepts only addresses found there. Targets that answer by location, as a CDN does, can give Cloudflare others than your program, and `settle` ends with `Unconfirmed`. The record stands, and the error names both answers.

Behind its proxy, Cloudflare answers with addresses of its own. `settle` accepts any that `previous` and `desired` do not hold. When a name leaves the proxy for IPv4 alone, `confirm` and `settle` wait for the old IPv6 answer to disappear. The same applies to IPv4 when moving to IPv6 alone. `Expectation::Absent` names the record that must disappear. Use `Expectation::key` to identify the name and type in any propagation result.

After `settle`, every name server is right, but resolvers can keep the old answer until its TTL has passed. Keep the old address serving until `cached_until` of the returned publication, or visitors get no response. For a record that leaves Cloudflare's proxy this is five minutes, in which your server has to stay reachable through the proxy.

If you lower the TTL before a move, wait until the old, longer one has passed. A new name can stay unknown for a while to a resolver that asked for it before.

## [05]-[FAILURES]

`ZoneClient::probe` asks the authoritative servers once. `confirm` waits for the provider’s receipts and then for the records to reach those servers. `ZoneClient::settle` uses one deadline to reread managed records, submit changes and confirm propagation. A zero budget returns `Refused` without sending a request. If the deadline passes after `apply` starts, submitted changes may still take effect. `settle` returns the last confirmation error if available, otherwise `Unconfirmed`.

If `is_rejected()` is true, nothing was written. After any other error, some records can be written, so plan again with `resumed`:
- `Unconfirmed` lists the records still awaiting proof and any objections from name servers
- `Partial` lists the records already written in `completed` and retains receipts for submitted changes
- `Stale` means that a record changed after `plan`. Read the new plan before you send it

Changing a name between `CNAME` and another type leaves it empty for a moment at Azure and DigitalOcean. If the program dies then, the name stays empty until you call again.

`apply`, `publish` and `settle` reread the planned records at the provider and report `Stale` on a change, even when a resumed plan has no writes left. Azure DNS also compares revisions during writes. Route 53 and Cloud DNS require exact deletions. At Cloudflare and DigitalOcean, another writer can change a row between read and write.

To delete a stored change that is unfinished, plan its `withdrawn()` with `resumed`. It takes away the earlier and the new records, whichever stand.

If you want other records before a stored change is finished, plan it with `resumed` and ask the plan for `is_begun`. While that is `false`, call `revised` with the new values on the stored publication. Otherwise `settle` first, and call `next` on what it returns.

## [06]-[ZONES]

To create a zone:
1. Call `create` of the account with the domain and your owner. Cloudflare needs `Zone Edit`, and the ID in `Account` unless the token lists one alone
2. Open the zone with the returned ID, and read its name servers with `Zone::delegation`
3. Enter them at your registrar, or publish them in the parent zone if it is yours
4. Wait until `Zone::is_delegated` returns true. Before that, `settle` cannot confirm a record

If the reply to `create` is lost, call it again with the same owner at AWS, Azure and Google, and it returns the zone it made. Cloudflare and DigitalOcean record no owner, so look for the domain yourself and store its ID.

`remove` refuses a zone that holds other records than its own `NS` and `SOA`, or that its parent still delegates to. After you end the delegation, wait until its TTL has passed.

- `settle` cannot confirm a private zone. Open it by its ID, write with `apply`, and check with `private_resolution`
- `ZoneClient::external` waits for records you write by hand at another provider
- `present_challenge` adds proof values beside existing `TXT` values. Confirmation accepts other values at that name
- Call `clean_up_challenge` with the same proof. Confirmation waits for its absence even when a previous attempt deleted it
- Resume a stored challenge with `plan`. It reads current sibling values before adding or removing proof values
