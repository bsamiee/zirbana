# [DNS]

`zirbana-dns` changes records of a public DNS zone at Route 53, Azure DNS, Cloudflare, DigitalOcean or Cloud DNS, and waits until every name server of the zone serves the change. It leaves records of others alone and continues an interrupted change. It also [moves a zone](#07-moves) from one of these providers to another while visitors use it.

What a Zirbana deployment does with records is in [routes](../../../docs/design/routes.md#03-dns_records).

## [01]-[PUBLISH_A_RECORD]

```toml
[dependencies]
serde_json = "1"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-dns = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

This function points `www.example.com` at an address, and a later call moves it.

```rust
use core::error::Error;
use core::time::Duration;
use std::fs;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{Publication, ZoneClient};

const FILE: &str = "www.example.com.json";

pub async fn point(token: &str, owner: Uuid, address: &str) -> Result<Publication, Box<dyn Error>> {
    let team = Arc::new(Team::connect(token, None)?);
    let zone = ZoneClient::open(team, "example.com", None).await?;
    let desired = RecordSet::parse("www.example.com", "A", Ttl::Seconds(300), [address])?;

    let stored = fs::read(FILE).ok().map(|text| serde_json::from_slice::<Publication>(&text)).transpose()?;
    let publication = stored.unwrap_or_else(|| Publication::new(&zone, owner, []));
    zone.publish(publication.revised([desired]), Duration::from_mins(5), async |stage: &Publication| Ok(fs::write(FILE, serde_json::to_vec(stage)?)?)).await
}
```

Create `owner` once and keep it. A `Publication` holds the records you want, those you published before them, and its stage. `publish` calls the last argument with it before each write and after each step, and the function above stores it. Without the last stored one, the package no longer knows which records are yours.

If the program dies or a call fails, call `point` again, with the same address or another one. It finds out what stands in the zone and goes on from there. `revised([])` takes the records away.

Programs need the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml), a Tokio runtime and outgoing port 53 over UDP and TCP.

### [01.1]-[STAGES]

| [INDEX] | [STAGE]    | [MEANING]                                      | [NEXT_STEP]                                       |
| :-----: | :--------- | :--------------------------------------------- | :------------------------------------------------ |
|  [01]   | `Unsent`   | Nothing was sent for these records             | Compares them with the zone                       |
|  [02]   | `Sent`     | Any part of the records can stand              | Compares again and writes what is left            |
|  [03]   | `Accepted` | Provider took them. `operation` can be pending | Asks the provider about it, then the name servers |
|  [04]   | `Served`   | Every name server answers with them            | None                                              |

Programs with a scheduler of their own call `ZoneClient::advance`, which performs the step of one stage. It returns the publication to store before the next call, and a `Progress`: `Stage` to go on at once, `Wait` with the `reason` and, when the provider knows it, how long to wait, `Rejected` with the error of a change that the provider refused, or `Done`. After `Rejected`, the returned publication is `Unsent` again. `collect` joins the `Progress` of many publications into the next one to act on.

### [01.2]-[PROOFS_FOR_CERTIFICATES]

Certificate authorities read a proof from a `TXT` record, for `*.shop.example` from `_acme-challenge.shop.example`. The owner of that domain can point the name at a zone of yours with a `CNAME`. `follow` says where the proof belongs, and `challenge` publishes it there.

```rust
use core::time::Duration;

use uuid::Uuid;
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::name_servers::resolver;
use zirbana_dns::{DnsError, Publication, ZoneClient};

pub async fn prove(zone: &ZoneClient, owner: Uuid, domain: &str, proofs: &[String]) -> Result<Publication, DnsError> {
    let location = ChallengeLocation::follow(&resolver()?, &format!("_acme-challenge.{domain}")).await?;
    zone.publish(zone.challenge(owner, &location, proofs)?, Duration::from_mins(5), async |_: &Publication| Ok(())).await
}
```

- `ChallengeLocation` has the last `name` of the chain and the `zone` you have to open for it. If the chain breaks, the error names the record
- Pass the proofs for a domain and its wildcard together, as both stand at one name
- Proofs get the shortest TTL that every zone of the provider accepts
- Other `TXT` values at that name stay as they are. Where a provider has one TTL for the whole set, the proofs take it over
- Take the proofs away with `revised([])` once the certificate is there
- Store the publication as in the first example, or a program that dies leaves the proofs behind

`Publication::beside_others` does the same for other record types: your values are published and withdrawn, and those of others at the name and type stay.

## [02]-[PROVIDERS]

Each provider is a feature, and none is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]             | [ZONE_ID]                     | [PERMISSION]                |
| :-----: | :------------- | :-------------------- | :---------------------------- | :-------------------------- |
|  [01]   | `aws`          | `aws::Account`        | Hosted zone ID                | Route 53 actions below      |
|  [02]   | `azure`        | `azure::Subscription` | Resource ID, or name in group | Role `DNS Zone Contributor` |
|  [03]   | `cloudflare`   | `cloudflare::Account` | Zone ID                       | `Zone Read`, `DNS Write`    |
|  [04]   | `digitalocean` | `digitalocean::Team`  | Domain                        | `domain:*`, `account:read`  |
|  [05]   | `google`       | `google::Project`     | Name of the managed zone      | Role `roles/dns.admin`      |

Account types are in [`zirbana-accounts`](../../cloud/accounts/README.md). Without an ID, `cloudflare::Account` covers every zone the token reads. With one, it refuses a zone of another account. Records at Route 53 need `ListHostedZonesByName`, `GetHostedZone`, `ListTagsForResources`, `ListResourceRecordSets`, `ChangeResourceRecordSets` and `GetChange`. Reading the capacity of a zone and removing it also need `GetHostedZoneLimit`, `GetDNSSEC` and `ListResourceRecordSetProtections`.

`ZoneClient::open` takes the domain of the zone, not a hostname in it, and the ID if the account has more than one.

### [02.1]-[RECORD_TYPES]

`RecordSet::parse` reads values as a zone file writes them, and `zone_values` gives each value in that form. Every provider holds `A`, `AAAA`, `CAA`, `CNAME`, `MX`, `NS`, `SRV` and `TXT`.

| [INDEX] | [PROVIDER]                      | [ALSO]                                                 |
| :-----: | :------------------------------ | :----------------------------------------------------- |
|  [01]   | Route 53, Cloud DNS, Cloudflare | `DS`, `HTTPS`, `NAPTR`, `PTR`, `SSHFP`, `SVCB`, `TLSA` |
|  [02]   | Azure DNS                       | `DS`, `NAPTR`, `PTR`, `TLSA`                           |
|  [03]   | DigitalOcean                    | None                                                   |

Azure DNS refuses `TXT` values outside UTF-8, and more than 4,096 characters in one `TXT` set. DigitalOcean refuses `TXT` with a backslash, and `CAA` with parameters or with `;` alone.

`ZoneClient::records` returns what a zone holds, and `Record::content` says what each record is. `Content::Set` can be written at another provider. `Alias`, `Routed`, `Managed` and `Signing` are records that their provider alone can answer: an address of its own resource, a routing policy or health check, a record of another product or the `SOA`, and the keys of a signed zone. `Routed` names each policy as the provider does, such as `Weight` or `geo`. `Record::set` returns the record set or an error that names which of them stands there.

`ZoneClient::values` gives each value at the names and types of some records, with its TTL. Without a provider, it asks the name servers of the zone.

### [02.2]-[CAPACITY]

`ZoneClient::check` answers for one record set without a request: name, type, TTL, proxy, a `CNAME` at the apex, and the number and form of its values. Before an address is known, `ZoneClient::check_ttl` does so for the TTL. `Ttl::Proxied` puts addresses or a `CNAME` behind the proxy of Cloudflare, which then chooses the TTL.

| [INDEX] | [PROVIDER]   | [TTL_IN_SECONDS]                  | [VALUES_IN_ONE_SET]                | [LIMIT_OF_THE_ZONE]                       |
| :-----: | :----------- | :-------------------------------- | :--------------------------------- | :---------------------------------------- |
|  [01]   | Route 53     | Any                               | 400, each up to 4,000 characters   | Record sets, read from the zone           |
|  [02]   | Azure DNS    | 1 and more                        | Read from the zone, 400 for `TXT`  | Record sets, read from the zone           |
|  [03]   | Cloudflare   | `Ttl::Automatic`, or 60 to 86,400 | 8,192 characters together, 10 `NS` | Records, unknown under an account's quota |
|  [04]   | DigitalOcean | 30 and more                       | Unknown                            | Unknown                                   |
|  [05]   | Cloud DNS    | Any                               | Read from the project              | Record sets, read from the project        |

Cloudflare proxies records of a zone once the parent zone names its servers. Until then, `refusals` names proxied records.

Zones on Cloudflare Enterprise accept 30 seconds, and no request says which zones do. `check` therefore passes 30 to 59 seconds. When the zone refuses such a TTL, the change ends with `DnsError::Unsupported` before Cloudflare takes any of it. A TTL above 2147483647 seconds is invalid for any provider.

`ZoneClient::capacity` reads the limits of the zone, what it uses of them, whether it is signed, and which records Route 53 protects from changes. A limit that no provider states is `None`. In `transaction`, the largest request a provider takes, `usize::MAX` stands for no limit.

`ZoneClient::refusals` returns every reason the provider would have to refuse some changes, and writes nothing: what `check` finds, more records than the quota has left, more at one name than one request takes, and records it protects. `ZoneClient::changes` calculates them from a publication. Each holds the present records it replaces, so that the quota counts them once.

`ZoneClient::send` writes such changes without a publication, for programs that decide themselves what is theirs. It checks no owner and waits for no name server.

`ZoneClient::contents` returns the records of a zone without the `NS` and `SOA` records of its apex and without those that sign it. `ZoneClient::holds` tells which of them belong to a publication.

## [03]-[OTHER_RECORDS]

Cloud DNS uses the project’s change quotas. Route 53 and Cloudflare also limit the size of each change. When the records at one name exceed a transaction limit, the client refuses the whole publication before the first write. At Cloudflare, a proxy at one address applies to both address families. A publication that would leave them with different proxy settings is refused.

Records at other names or of other types are never changed. If your name and type hold a value you did not publish, `publish` refuses, even when it is the value you want. The same happens when somebody edited your record. `ZoneClient::changes` compares without writing and returns each change, or that refusal. It returns none once the zone holds the records, and none for a zone that `external` opened, as you write its records yourself.

Delete such a record at the provider, or pass it to `Publication::new` as already published to take it over. State its value and TTL, with one set for each TTL at Cloudflare and DigitalOcean. At Cloudflare and Azure, a record that names another `owner` cannot be taken over. One that names none can.

Programs can publish the same name in the same moment. Cloudflare and DigitalOcean then hold the records of both, visitors reach either, and each program gets that refusal. Withdraw one of them with `revised([])`, which leaves the records of the other. Elsewhere the second write is rejected.

From `Sent` on, a record with a value you sent counts as yours, as the request can have written it although its answer was lost. Cloudflare and Azure name the owner of a record, so an equal one that somebody else created since is refused there. At the other providers, and for `TXT` at Azure, nobody can tell them apart, and you would later delete it.

## [04]-[NAME_SERVERS]

Publications are served when every server the parent zone delegates to answers with them. `ZoneClient::listed` asks the servers of this copy of the zone instead, while the parent still delegates to another one. Both find addresses through the resolver of the system, unless `with_resolver` names another.

`Delegation::read` returns what each server of the parent answers, silent ones included. `serves_zone` marks a server that holds the zone itself and answers from it, as when one provider holds parent and child on the same servers. `share` says whether the servers of a zone get all of the delegation, a part of it or none.

`lifetime` asks for the longest time a resolver can hold that answer. It keeps the `NS` records of the parent and their addresses for their TTL. Just before that ends it can ask the zone for its own `NS` records and keep those for their TTL too, so `lifetime` is the sum of both. It is an error while a server that could state a longer one has not answered. `ds_ttl` asks the parent for the TTL of a `DS` record, which has to run out as well after you removed that record.

### [04.1]-[PROXIED_ANSWERS]

Cloudflare can answer a `CNAME` with addresses. The package then resolves the target and accepts only addresses found there. Targets that answer by location, as a CDN does, can give Cloudflare others than your program, and `publish` ends with `Unconfirmed`. The record stands, and the error names both answers.

Behind its proxy, Cloudflare answers with addresses of its own. Any that your records do not hold are accepted. When a name leaves the proxy for IPv4 alone, `publish` waits until the old IPv6 answer is gone, and the other way round.

### [04.2]-[FORMER_ANSWERS]

After `publish`, every name server is right, but resolvers and browsers can keep the former answer until its TTL has passed. Keep the old address serving until `cached_until` of the returned publication, or visitors get no response. A browser can ask just before the TTL ends, and keeps the answer for at least a minute whatever its TTL, so that minute is included. For a record that leaves Cloudflare's proxy, your server has to stay reachable through the proxy for six minutes.

`ZoneClient::proofs` asks each name server of a publication once. Each `Propagation` prints which server answers what. `former_answers` of the publication lists what resolvers can still answer, with the time until which they can.

If you lower the TTL before a move, wait until the old, longer one has passed. A new name can stay unknown for a while to a resolver that asked for it before.

## [05]-[FAILURES]

`publish` has one deadline for everything. A failed call leaves the stored publication at the stage that is true, so the next call needs to know nothing else.

If `is_rejected()` is true, the step that failed wrote nothing. A change the provider rejects goes back to `Unsent` when none of its records stand. After any other error, some records can be written:
- `Unconfirmed` lists the records still awaiting proof with the answer of each name server, or holds the failure that kept them from being asked
- `Partial` says that some records of the change stand, or those of one copy of a moving zone, and holds the failure of the others

`kind()` tells whether to repeat the call (`TimedOut`, `ResourceBusy`), to get a right (`PermissionDenied`) or to change the records (`InvalidInput`).

After a write that failed, `publish` compares again, and goes on by itself if the zone has changed since. That is so when a part was written or an answer was lost. It is also so when somebody writes between the comparison and the write, as Route 53, Cloud DNS and Azure DNS then reject the change. Cloudflare and DigitalOcean accept it, so such an edit of the same record is lost.

Changing a name between `CNAME` and another type leaves it empty for a moment at Azure and DigitalOcean. If the program dies then, the name stays empty until you call again.

## [06]-[ZONES]

To create a zone:
1. Call `create` of the account with the domain and your owner
2. Open the zone with the returned ID, and read its name servers with `Zone::delegation`
3. Enter them at your registrar, or publish them in the parent zone if it is yours
4. Wait until `Delegation::share` returns `Share::Whole`, which means that every server of the parent names servers of this zone alone

For `create`, Cloudflare needs `Zone Write`, and the ID in `Account` unless the token lists one alone.

If the reply to `create` is lost, call it again with the same owner at AWS, Azure and Google, and it returns the zone it made. Cloudflare and DigitalOcean record no owner, so look for the domain yourself and store its ID.

Name servers of a public zone answer before the parent delegates to them. `ZoneClient::listed` asks them instead of the delegated ones, so you can fill and prove a zone first. Public name servers never answer for a private zone. Open it by its ID. `publish` then ends once the provider has finished the change, as only a resolver inside its network can answer. `ZoneClient::external` opens a zone whose records you write by hand at another provider.

### [06.1]-[APEX]

Resolvers can hold the delegation of a zone for the TTL of its own `NS` records, which is up to 2 days. Lower it that long before you move the domain to other name servers:

```rust
use std::collections::BTreeMap;

use zirbana_dns::records::RecordType;
use zirbana_dns::{DnsError, ZoneClient};

pub async fn shorten_delegation(zone: &ZoneClient) -> Result<BTreeMap<RecordType, u32>, DnsError> {
    let former = zone.apex_ttls().await?;
    zone.set_apex_ttls(&BTreeMap::from([(RecordType::NS, 300)])).await?;
    Ok(former)
}
```

`apex_ttls` reads the TTL of the `NS` and `SOA` records at the provider. `set_apex_ttls` sends the TTLs you name, as far as they differ, and leaves the values of the records. Pass the former TTLs to undo it. What the provider does not state is missing from them. Cloudflare changes the TTL of `NS` for zones with Foundation DNS and refuses it for others.

### [06.2]-[REMOVAL]

`delete` and `remove` of the account refuse a zone that would leave somebody without an answer:
- It holds records beside the `NS` and `SOA` of its apex
- It is signed. Take its `DS` record out of the parent zone, wait for the TTL of that record, then end the signing at the provider
- Route 53 protects a record in it
- Servers of the parent zone name one of its servers, or give no answer about it. One that holds the zone itself does not count

`ZoneClient::check_removal` answers the same without removing anything. After you end the delegation, wait until its TTL has passed.

## [07]-[MOVES]

`MoveClient` moves a zone to another provider while both copies serve. It copies the records, compares the answers of the new name servers, follows the delegation at the parent zone, and keeps both copies equal until no resolver can hold the old delegation.

Create the zone at the new provider as in [zones](#06-zones), and let `lead` go on until the source is free:

```rust
use core::error::Error;
use core::time::Duration;
use std::fs;
use std::sync::Arc;

use zirbana_dns::moves::{Copies, Move, MoveClient};
use zirbana_dns::{Progress, ZoneProvider};

const FILE: &str = "example.com.move.json";

pub async fn lead(accounts: Copies<Arc<dyn ZoneProvider>>, ids: Copies<Option<&str>>, tell: impl Fn(&Progress)) -> Result<Move, Box<dyn Error>> {
    let client = MoveClient::new(accounts, None)?;
    let current = match fs::read(FILE).ok() {
        Some(text) => serde_json::from_slice(&text)?,
        None => client.begin("example.com", ids).await?,
    };
    let store = async |stage: &Move, progress: &Progress| {
        tell(progress);
        Ok(fs::write(FILE, serde_json::to_vec(stage)?)?)
    };
    client.lead(current, Duration::from_mins(1), store).await
}
```

`lead` calls its last argument after each step with the `Move` to store and its `Progress`. In a `Wait`, `is_blocked` says that a person has to act on `reason`. The usual one is `DnsError::Undelegated`, with the name servers to enter at the registrar. The move goes on meanwhile, as it carries over what others edit, and looks again after the pause you pass. When it has just written records, it looks again as soon as `after` says. Once it is known until when resolvers can still ask the source, `reason` is `DnsError::Held` with that time.

Call the function again after any failure. The move looks at both copies and at the parent zone before it writes, so an interrupted one goes on where it stopped. It finds the zones by the IDs in the stored `Move`, also when the former provider no longer lists the source under its domain. Programs with a scheduler of their own call `advance`, which takes one step.

Pass the client of the parent zone as the second argument of `new` if that zone is yours. The move then changes its `NS` records by itself. Name servers inside the moving zone need their addresses in the parent zone first, and the move waits until they stand there.

### [07.1]-[STAGES]

| [INDEX] | [STAGE]      | [MEANING]                                          | [ENDS]                                                            |
| :-----: | :----------- | :------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `Staging`    | Records are copied to the destination              | Its own name servers answer with all of them                      |
|  [02]   | `Delegating` | Destination is complete, visitors go to the source | Any server of the parent names the destination                    |
|  [03]   | `Draining`   | Visitors can reach both copies                     | `until` has passed, and every server of the parent names it alone |
|  [04]   | `Left`       | Nobody asks the source any more                    | You can remove the source                                         |

- `lifetime` is the longest time a resolver can hold the old delegation. It grows with the TTLs that `Delegating` still finds, and never shrinks
- `until` starts once every server of the parent names the destination alone, and anew when one names the source again
- Silent servers of the parent prove nothing. The move waits for their answer
- Shorten the TTL at the [apex](#061-apex) before the move to drain sooner. The TTL that the parent zone gives the delegation stays

### [07.2]-[OBSTACLES]

`Staging` waits with `DnsError::Unmovable` before the first write, and names every obstacle at once. When a server of the parent already names the destination, `Staging` first copies whatever the destination can hold:
- Records their provider alone can answer, such as an alias of Route 53 or a routing policy
- Records behind the proxy of Cloudflare. A new zone has no proxy before its parent zone names it, so publish the address itself first
- Record types, values, TTLs and numbers of records the destination does not accept, and a `CNAME` at the apex where it takes none
- Records the destination already holds with another content
- Signatures of the zone. Take its `DS` record out of the parent zone, wait for the TTL of that record and end the signing first

`Move` remembers the TTL of a `DS` record it saw, and `advance` waits by itself until no resolver can hold it. Nothing shows a `DS` record that was removed before the first call. If the source is still signed then, wait for that TTL before you end the signing.

`ZoneClient::move_refusals` finds what is known before the destination exists, from the account that would hold it.

Copies hold the name, type, TTL and values of a record. Comments, tags and marks of an owner stay behind. An automatic TTL of Cloudflare becomes 300 seconds elsewhere. Where a provider holds values of one name and type with different TTLs, the copy takes the shortest.

### [07.3]-[EDITS_DURING_A_MOVE]

Other people can go on editing the zone. Each call of `advance` compares both copies with the records they last had in common:
- Edits in the copy visitors go to are written to the other one. Visitors go to the source until a server of the parent names the destination
- Edits at the source between the last call and the new delegation still reach the destination. Records deleted in that time stay there and are named
- Edits in the copy visitors do not go to stay there, and `DnsError::Diverged` names each. Give both copies the same records to settle it
- While an edit of a name is unsettled, no other record of that name is copied
- Copies that lost all of their records take none from the other one
- Records that stand at the source alone keep the move from ending after `until`. Records deleted there do not, so you can empty it

Cloudflare and DigitalOcean change a record without a condition. An edit that somebody makes in the same moment as the move writes that record is lost.

`compare` returns the same without writing: what is `due`, and the `obstacles` that `advance` would name. `apply` writes what it found due. Store the record of the comparison before you call it.

### [07.4]-[DELETED_ZONES]

Somebody can delete a copy before the move has ended.

| [INDEX] | [DELETED]   | [STAGE]                 | [ANSWER]                                                                                 |
| :-----: | :---------- | :---------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Source      | `Staging`               | Error of kind `NotFound`. Nobody knows what the destination lacks                        |
|  [02]   | Source      | `Delegating`            | Move goes on. `DnsError::Missing` tells that visitors need the new delegation now        |
|  [03]   | Source      | `Draining`              | Move ends at `until`. `DnsError::Missing` tells that some visitors can get no answer yet |
|  [04]   | Destination | `Staging`, `Delegating` | Error of kind `NotFound`. Create another zone and begin a new move                       |
|  [05]   | Destination | `Draining`              | Error of kind `NotFound`. `withdraw` leads visitors back to the source                   |

One provider can hold the parent zone and the source on the same name servers, as DigitalOcean does. They answer from the source for as long as it exists, whatever the parent zone delegates. The move then waits until you deleted the source by hand, and asks for it once the destination is complete.

### [07.5]-[PUBLICATIONS_DURING_A_MOVE]

Take the client of a zone from the move while it is open. It publishes as any other, writes each change to both copies and proves it at the name servers of each:

```rust
use core::time::Duration;

use zirbana_dns::moves::{Move, MoveClient};
use zirbana_dns::records::RecordSet;
use zirbana_dns::{DnsError, Publication};

pub async fn point(client: &MoveClient, current: &Move, publication: Publication, desired: RecordSet) -> Result<Publication, DnsError> {
    let zone = client.publisher(current);
    zone.publish(publication.revised([desired]), Duration::from_mins(5), async |_: &Publication| Ok(())).await
}
```

- Publications are the same as without a move, and both copies go through one stage together. Those from before the move go on as they are
- When one copy fails, the other keeps its change. The next call with the stored value writes the missing one alone
- Nothing is sent before both copies were compared
- What was sent to one copy counts as yours in the other, as the move can bring it there without your mark
- `challenge` gives a proof the longest TTL either copy asks for. Ask the authority once `publish` succeeded, as it can reach either
- `changes` returns what is left to write in both copies
- `Publication::carried` gives the one to go on with in another copy, such as `zones.destination` of a `Move` that has ended

### [07.6]-[TURNING_BACK]

`withdraw` answers what happens when you want to stay with the source. It returns the move in the other direction, which has already `Left` while nobody was sent to the destination. Lead any other one with the same client, as `is_returning` in the `Move` says where it goes. `Move::home` is the copy that the records began in.
