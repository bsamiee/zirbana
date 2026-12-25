# [DNS]

`zirbana-dns` changes records of a public DNS zone at Route 53, Azure DNS, Cloudflare, DigitalOcean or Cloud DNS. It then asks every name server of the zone until all of them serve the change. Records of others stay as they are, and an interrupted change can be continued.

[Routes](../../../docs/design/routes.md#03-dns_records) of a Zirbana project publish their hostnames through it.

## [01]-[USE]

```toml
[dependencies]
serde_json = "1"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-dns = { version = "0.0.0", features = ["digitalocean"] }
```

Point `www.example.com` at an address, and move it with a later call.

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
    let resumed = stored.as_ref().is_some_and(|last| last.previous != last.desired);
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

`Publication` holds the records you published last as `previous`, and those you want as `desired`. Store it before you send anything. `settle` returns it with both equal once all name servers agree, and until then they differ. If the program dies or a call fails, call `point` again. It finishes the stored change, and only the call after that brings a new address.

`owner` is a UUID you create once and keep. An empty `desired` deletes the records. Call `next` on a finished publication alone, as it forgets which records an unfinished one replaces.

If you want other records before a stored change is finished, plan it with `resumed` and ask the plan for `is_begun`. While that is `false`, put the new values in `desired` of the stored publication. Otherwise `settle` the plan first, and call `next` on what it returns.

## [02]-[OWN_RECORDS]

`plan` reads the zone and accepts a record as yours if `previous` states its value and TTL. Cloudflare holds your `owner` in the comment of a record, and Azure in its metadata. A record that names another owner there is refused, whatever `previous` says.

Cloudflare and DigitalOcean can hold values of one name and type with different TTLs. State a set for each TTL in `previous`, as `changes` of a plan does. `desired` takes one set for a name and type.

- Records at other names or of other types are never changed
- Foreign values at your name and type end `plan` with `DnsError::Refused`, even if they are what you want
- To take such a record over, state it in `previous`. Otherwise delete it
- If somebody edited your record, `plan` refuses it until the value is back or the record is gone. Deleted ones are created again

Pass `resumed` as `true` only if a request for this publication may have been sent. `plan` then accepts a desired value as written by you. Only Cloudflare can tell that your owner wrote it. Elsewhere you take over an equal record that names no other owner, and delete it later as your own.

## [03]-[WRITES]

One plan can take more than one request. What a request holds is written whole or not at all.

| [INDEX] | [PROVIDER]          | [ONE_REQUEST]                            | [CHANGED_SINCE_PLAN]  |
| :-----: | :------------------ | :--------------------------------------- | :-------------------- |
|  [01]   | Route 53, Cloud DNS | Up to 1,000 values, a name never divided | Refused               |
|  [02]   | Cloudflare          | Up to 200 records, a name never divided  | Not noticed, replaced |
|  [03]   | Azure DNS           | One name and type                        | Refused               |
|  [04]   | DigitalOcean        | One value                                | Not noticed, replaced |

If the program is cut between requests, the earlier ones stay in place. New records are written before old ones are deleted, unless a `CNAME` needs the name. At Azure and DigitalOcean, changing between `CNAME` and another type therefore leaves the name empty for a moment, and after a cut until you resume.

`settle` sends the plan as it is, so call it right after `plan`. If somebody approves the plan first, store it as JSON and send it with `apply`. That reads the records again and refuses the plan with `DnsError::Stale` if one of them changed. Follow it with `confirm`, which looks once. Repeat it until it returns the publication.

After an error the library reads the records again, so a change whose reply was lost still succeeds.

- `DnsError::Partial`: some changes are in place, and `standing` names those it knows of. Plan again with `resumed`
- `DnsError::Unconfirmed`: the time ended before all name servers agreed, and the records stay. Plan again with `resumed`, or repeat `confirm`
- `DnsError::Stale`: somebody else wrote at the same time. Plan again with `resumed`, and read the changes before you send them
- Any other error: `rejected` is true if nothing was written. Otherwise plan again with `resumed`

## [04]-[PROOF]

Route 53 and Cloud DNS report when a change is done, and `settle` waits for that. It then asks the parent zone for the name servers and puts the question to each address of each server, past every cache. Values and TTL have to match, and deleted records have to be gone. Behind Cloudflare's proxy, addresses other than your own prove the record. Cloudflare can also answer a `CNAME` with addresses, and then any address proves it, also the one of an earlier record.

- Your program needs a Tokio runtime and outgoing port 53 over UDP and TCP
- Servers that do not answer hold the proof back. `Unconfirmed` names each server that is not right and what it said
- Zones their parent does not delegate to cannot prove a new record. Send it with `apply`, and confirm it after the delegation

Then every name server is right, but resolvers can keep the old answer until its TTL has passed. `cached_until` of the returned publication says when the last one forgets it. Keep the old address serving until then. A TTL you lower helps only after the old, longer one has passed. A resolver that asked for a name before it existed can also keep that answer, which `cached_until` does not know.

`ZoneClient::external` proves records you write by hand at another provider. `settle` changes nothing there and waits for them.

## [05]-[ZONES]

`ZoneClient::open` finds the public zone of a domain. State the domain of the zone, not a hostname in it. If the account has more than one for it, the error names their IDs, and you pass one.

| [INDEX] | [FEATURE]      | [ACCOUNT]             | [ZONE_ID]                     | [PERMISSION]                |
| :-----: | :------------- | :-------------------- | :---------------------------- | :-------------------------- |
|  [01]   | `aws`          | `aws::Account`        | Hosted zone ID                | Route 53 actions below      |
|  [02]   | `azure`        | `azure::Subscription` | Resource ID, or name in group | Role `DNS Zone Contributor` |
|  [03]   | `cloudflare`   | `cloudflare::Account` | Zone ID                       | `Zone Read`, `DNS Edit`     |
|  [04]   | `digitalocean` | `digitalocean::Team`  | Domain                        | Scopes `domain:*`           |
|  [05]   | `google`       | `google::Project`     | Name of the managed zone      | Role `roles/dns.admin`      |

No feature is on by default. The accounts are in [`zirbana-accounts`](../../cloud/accounts/README.md). Without an ID, `cloudflare::Account` covers every zone the token reads. With one, it refuses a zone of another account. Records at Route 53 need `ListHostedZonesByName`, `GetHostedZone`, `ListTagsForResources`, `ListResourceRecordSets`, `ChangeResourceRecordSets` and `GetChange`. For another provider, implement `ZoneProvider`.

To create a zone:
1. Call `create` of the account with the domain and your owner. Cloudflare needs `Zone Edit`, and the ID in `Account` unless the token lists one alone
2. Open the zone with the returned ID. `Zone::delegation` states the `NS` records its parent needs
3. Enter those name servers at your registrar, or publish the records in the parent zone if it is yours
4. Wait until `Zone::is_delegated` returns true

If the reply to `create` is lost, repeat it with the same owner at AWS, Azure and Google, and it returns the zone it made. A domain that has another public zone is refused there. Cloudflare and DigitalOcean record no owner, so open the domain to see whether the zone exists, and store its ID yourself.

`remove` deletes an empty zone that nobody asks any more. It refuses one its parent still delegates to, or with records other than its own `NS` and `SOA`. Take the delegation away and let its TTL pass before you remove the zone, as resolvers keep asking its servers until then.

Private zones open by their ID. `apply` writes them, and `private_resolution` asks a resolver you name, since no public server can prove them.

## [06]-[RECORDS]

`RecordSet::parse` reads values as a zone file writes them, and holds all values of one name and type. Names accept Unicode.

- `A`, `AAAA`, `CAA`, `CNAME`, `HTTPS`, `MX`, `NS`, `PTR`, `SRV`, `SVCB` and `TXT` are supported. DNSSEC records are not
- Azure DNS has no `HTTPS` and `SVCB`. DigitalOcean has neither them nor `PTR`, and no `TXT` value that needs a backslash
- `Ttl::Automatic` and `proxied` are for Cloudflare. Proxied records take no TTL in seconds

`present_challenge` and `clean_up_challenge` plan the `TXT` value a certificate authority asks for. Values of others at that name stay, whoever owns them. Send each plan with `settle`.
