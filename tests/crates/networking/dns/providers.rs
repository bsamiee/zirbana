use core::{assert_matches, slice::from_ref};
use std::{collections::BTreeSet, sync::Arc};

use itertools::Itertools;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Location, Lookup, Provider, ProviderError, Refusal, Supplier, cloudflare};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, accounts, online, orders_once, swept};
use zirbana_dns::capabilities::Unsupported;
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{ApexTtls, Content, Zone};
use zirbana_dns::{DnsError, Publication, RecordChange, ZoneClient, ZoneProvider};

use crate::publications::SHOP;

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const OTHER: &str = "example.org";
const TTL: Ttl = Ttl::Seconds(600);

const FORMS: [(&str, &str, &str, &[Provider]); 23] = [
    ("www", "A", "192.0.2.1", &[]),
    ("www", "AAAA", "2001:db8::1", &[]),
    ("www", "CAA", r#"0 issue "ca.example""#, &[]),
    ("www", "CAA", r#"0 issue ";""#, &[Provider::Digitalocean]),
    ("www", "CAA", r#"0 issue "ca.example; policy=ev""#, &[Provider::Digitalocean]),
    ("www", "CAA", r#"128 iodef "mailto:team@example.net""#, &[]),
    ("shop", "CNAME", "example.com.", &[]),
    ("team", "DS", "60485 13 2 d4b7d520e7bb5f0f67674a0cceb1e3e0614b93c4f9e99b8383f6a1e4469da50a", &[Provider::Digitalocean]),
    ("www", "HTTPS", "1 . alpn=h2,h3 port=8443", &[Provider::Azure, Provider::Digitalocean]),
    ("mail", "MX", "10 mx.example.net.", &[]),
    ("sip", "NAPTR", r#"100 10 "S" "SIP+D2U" "" _sip._udp.example.net."#, &[Provider::Digitalocean]),
    ("sip", "NAPTR", r#"100 20 "U" "E2U+sip" "!^(.*) (.*)$!sip:\\1@example.net!" ."#, &[Provider::Digitalocean]),
    ("team", "NS", "ns1.example.net.", &[]),
    ("7", "PTR", "host.example.net.", &[Provider::Digitalocean]),
    ("_sip._tcp", "SRV", "10 60 5060 sip.example.net.", &[]),
    ("host", "SSHFP", "4 2 a87f1b687ac0e57d2a081a2f282672334d90ed316d2b818ca9580ea384d92401", &[Provider::Azure, Provider::Digitalocean]),
    ("_svc", "SVCB", "7 svc.example.net. ipv4hint=192.0.2.1,192.0.2.2 key667=hello", &[Provider::Azure, Provider::Digitalocean]),
    ("_443._tcp.www", "TLSA", "3 1 1 0c72ac70b745ac19998811b131d662c9ac69dbdbe7cb23e5b514b56664c5d3d6", &[Provider::Digitalocean]),
    ("www", "TXT", "\"grün und gut\"", &[]),
    ("www", "TXT", r#""v=DKIM1; k=rsa" "p=MIIB""#, &[]),
    ("www", "TXT", r#""""#, &[]),
    ("www", "TXT", r#""a\\b""#, &[Provider::Digitalocean]),
    ("www", "TXT", r#""\255""#, &[Provider::Azure, Provider::Digitalocean]),
];

fn with_provider(provider: Provider, run: impl AsyncFnOnce(&Internet, &Arc<dyn ZoneProvider>) -> Outcome) -> Outcome {
    let (shelf, connect): (Shelf, fn() -> Outcome<Arc<dyn ZoneProvider>>) = match provider {
        Provider::Azure => (
            Shelf::azure(|objects| {
                let zone = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/dnszones/example.org";
                let alias = json!({ "TTL": 3_600, "targetResource": { "id": "/subscriptions/prod/resourceGroups/theirs/providers/Microsoft.Network/publicIPAddresses/theirs" } });
                objects.publish("dnsZones", &json!({ "properties": { "maxNumberOfRecordSets": 200 } }));
                objects.stock("dnsZones", zone, &json!({ "id": format!("/{zone}"), "name": OTHER, "location": "global" }));
                objects.stock("A", &format!("{zone}/a/0/25"), &json!({ "id": format!("/{zone}/A/0%2F25"), "name": "0/25", "type": "Microsoft.Network/dnsZones/A", "etag": "1", "properties": alias }));
            }),
            || Ok(Arc::new(accounts::azure(Some("shop"), None)?)),
        ),
        Provider::Cloudflare => (
            Shelf::cloudflare(|objects| {
                objects.stock("zones", "zones/other", &json!({ "id": "other", "name": OTHER }));
                objects.stock("dns_records", "zones/other/dns_records/managed", &json!({ "id": "managed", "name": "0/25.example.org", "meta": { "read_only": true } }));
                objects.stock("zones", "zones/left", &json!({ "id": "left", "name": "moving.example", "status": "moved" }));
                objects.stock("zones", "zones/new", &json!({ "id": "new", "name": "moving.example", "status": "pending", "vanity_name_servers": ["ns1.moving.example"] }));
                objects.stock("zones", "zones/books", &json!({ "id": "books", "name": "xn--bcher-kva.example" }));
                objects.stock("zones", "zones/proxied", &json!({ "id": "proxied", "name": "proxied.example", "type": "partial" }));
            }),
            || Ok(Arc::new(cloudflare_account(None)?)),
        ),
        Provider::Google => (
            Shelf::google(|objects| {
                let quota = json!({ "rrsetAdditionsPerChange": 2, "rrsetDeletionsPerChange": 2, "totalRrdataSizePerChange": 100_000, "resourceRecordsPerRrset": 100, "rrsetsPerManagedZone": 200 });
                objects.stock("projects", "dns/v1/projects/prod", &json!({ "quota": quota }));
                let private = [("inside", "7001", "inside.example.", "off"), ("signed", "7002", "signed.example.", "on"), ("aliased", "7003", "aliased.example.", "off")];
                private.into_iter().for_each(|(name, id, domain, signing)| {
                    let zone = json!({ "name": name, "id": id, "dnsName": domain, "visibility": "private", "dnssecConfig": { "state": signing } });
                    objects.stock("managedZones", &format!("dns/v1/projects/prod/managedZones/{name}"), &zone);
                });
                [("first", "7004"), ("second", "7005")].into_iter().for_each(|(name, id)| {
                    objects.stock("managedZones", &format!("dns/v1/projects/prod/managedZones/{name}"), &json!({ "name": name, "id": id, "dnsName": "twice.example." }));
                });
                let alias = json!({ "name": "aliased.example.", "type": "ALIAS", "ttl": 300, "rrdatas": ["balancer.example.net."] });
                objects.stock("rrsets", "dns/v1/projects/prod/managedZones/aliased/rrsets/aliased.example. ALIAS", &alias);
                let zone = "dns/v1/projects/prod/managedZones/other";
                let policy = json!({ "geo": { "items": [{ "location": "europe-west1", "rrdatas": ["198.51.100.4"] }] } });
                objects.stock("managedZones", zone, &json!({ "name": "other", "id": "7000", "dnsName": "example.org." }));
                objects.stock("rrsets", &format!("{zone}/rrsets/0%2F25.example.org. A"), &json!({ "name": "0/25.example.org.", "type": "A", "ttl": 300, "routingPolicy": policy }));
            }),
            || Ok(Arc::new(accounts::google("prod", Location::default())?)),
        ),
        _ => (
            Shelf::digitalocean(|objects| {
                objects.stock("domains", "domains/example.org", &json!({ "name": OTHER }));
                objects.stock("records", "domains/example.org/records/7000", &json!({ "id": 7_000, "name": "0/25", "type": "A", "data": "198.51.100.4" }));
                objects.stock("domains", "domains/later.example", &json!({ "name": "later.example" }));
                objects.stock("records", "domains/later.example/records/7001", &json!({ "id": 7_001, "name": "www", "type": "FUTURE", "ttl": 300, "data": "198.51.100.4" }));
            }),
            || Ok(Arc::new(accounts::digitalocean(None)?)),
        ),
    };
    online(shelf, async |internet| run(internet, &connect()?).await)
}

fn cloudflare_account(id: Option<&str>) -> Result<cloudflare::Account, ProviderError> { Ok(cloudflare::Account { client: cloudflare::Client::connect("token")?, id: id.map(str::to_owned) }) }

async fn open_zone(zones: &Arc<dyn ZoneProvider>) -> Outcome<ZoneClient> {
    let id = zones.create(DOMAIN, SHOP).await?.id;
    Ok(ZoneClient::open(Arc::clone(zones), DOMAIN, id.as_deref()).await?)
}

fn created(sets: &[RecordSet]) -> Vec<RecordChange> { sets.iter().map(|set| RecordChange { key: set.key().clone(), previous: Vec::new(), desired: Some(set.clone()) }).collect() }

async fn write_records(zone: &ZoneClient, sets: &[RecordSet]) -> Result<(), DnsError> { zone.send(&created(sets), Some(SHOP)).await.map(drop) }

async fn beside(zone: &ZoneClient, known: &BTreeSet<RecordKey>) -> Result<BTreeSet<RecordKey>, DnsError> {
    Ok(zone.contents().await?.into_iter().map(|row| row.observed.key).filter(|key| !known.contains(key)).collect())
}

async fn held(zone: &ZoneClient) -> Result<BTreeSet<RecordSet>, DnsError> { zone.contents().await?.iter().map(|row| row.observed.set().cloned()).collect() }

fn address(name: &str, ttl: Ttl, value: &str) -> Result<RecordSet, DnsError> { RecordSet::parse(name, "A", ttl, [value]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SELECTION]

#[rstest]
fn a_zone_is_ordered_once(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, async |internet, zones| orders_once::<Zone, _>(internet, &**zones, async || Ok(()), |()| DOMAIN).await)
}

#[test]
fn a_cloudflare_zone_of_another_account_is_refused() -> Outcome {
    with_provider(Provider::Cloudflare, async |_, _| {
        let read = async |id: &str| Supplier::<Zone>::find(&cloudflare_account(Some(id))?, Lookup::Id("other")).await.map(|found| found.is_some());
        assert!(read("023e105f4ecef8ad9ca31a8372d0c353").await?, "the zone is in the selected account");
        assert_matches!(read("theirs").await.map_err(|error| error.refusal()), Err(Some(Refusal::Invalid(_))));
        Ok(())
    })
}

#[test]
fn a_domain_opens_the_zone_that_answers_for_it() -> Outcome {
    with_provider(Provider::Cloudflare, async |_, zones| {
        let moving = ZoneClient::open(Arc::clone(zones), "moving.example", None).await?;
        assert_eq!(moving.zone().identity.id, "new", "Cloudflare deletes a zone that its parent has left");
        assert_eq!(moving.zone().observed.name_servers, BTreeSet::from(["ns1.moving.example".to_owned()]), "names of its own replace the assigned ones");
        assert_eq!(ZoneClient::open(Arc::clone(zones), "bücher.example", None).await?.zone().identity.id, "books");
        ZoneClient::open(Arc::clone(zones), "proxied.example", Some("proxied")).await?.zone().observed.require_public()?;
        Ok(())
    })
}

#[test]
fn a_domain_with_two_zones_needs_an_id() -> Outcome {
    with_provider(Provider::Google, async |internet, zones| {
        let open = async |id: Option<&'static str>| ZoneClient::open(Arc::clone(zones), "twice.example", id).await;
        assert_matches!(open(None).await.err(), Some(DnsError::Provider(ProviderError::Unusable { .. })));
        assert_eq!(open(Some("second")).await?.zone().identity.immutable, "7005");
        assert_matches!(open(Some("other")).await.err(), Some(DnsError::Refused { .. }), "zone other serves {OTHER}");
        let ordered = zones.create("twice.example", SHOP).await.map_err(|error| error.refusal());
        assert_matches!(ordered, Err(Some(Refusal::State(_))), "a third zone would split the domain further");
        assert_eq!(internet.written(), 0);
        Ok(())
    })
}

// --- [CAPACITY]

#[rstest]
#[case::azure(Provider::Azure, 198)]
#[case::cloudflare(Provider::Cloudflare, 100)]
#[case::google(Provider::Google, 198)]
fn one_change_more_than_a_zone_can_hold_is_refused_as_a_whole(#[case] provider: Provider, #[case] fitting: usize) -> Outcome {
    let sets = (0..=fitting).map(|host| RecordSet::parse(&format!("host-{host}.{DOMAIN}"), "A", TTL, ["192.0.2.1", "192.0.2.2"])).collect::<Result<Vec<_>, _>>()?;
    with_provider(provider, async |_, zones| {
        let zone = open_zone(zones).await?;
        assert_matches!(zone.refusals(&created(&sets)).await?.as_slice(), [DnsError::Refused { .. }], "Cloudflare counts addresses, the others sets with those of the apex, and each stops at 200");
        assert_eq!(zone.refusals(&created(sets.get(1..).unwrap_or_default())).await?.len(), 0);
        Ok(())
    })
}

#[rstest]
#[case::azure(Provider::Azure, &["example.com. CNAME", "automatic.example.com. A", "many.example.com. A", "proxied.example.com. A"])]
#[case::cloudflare(Provider::Cloudflare, &["brief.example.com. A"])]
#[case::digitalocean(Provider::Digitalocean, &["example.com. CNAME", "automatic.example.com. A", "brief.example.com. A", "proxied.example.com. A"])]
#[case::google(Provider::Google, &["example.com. CNAME", "automatic.example.com. A", "proxied.example.com. A", "three.example.com. A"])]
fn every_set_a_zone_cannot_hold_is_named_before_a_write(#[case] provider: Provider, #[case] refused: &[&str]) -> Outcome {
    let many = (1..=21).map(|host| format!("192.0.2.{host}")).collect_vec();
    let sets = [
        RecordSet::parse(DOMAIN, "CNAME", TTL, ["shop.example.net"])?,
        address("automatic.example.com", Ttl::Automatic, "192.0.2.1")?,
        address("brief.example.com", Ttl::Seconds(10), "192.0.2.1")?,
        RecordSet::parse("many.example.com", "A", TTL, many.iter().map(String::as_str))?,
        address("proxied.example.com", Ttl::Proxied, "192.0.2.1")?,
        address("three.example.com", TTL, "192.0.2.1")?,
        RecordSet::parse("three.example.com", "AAAA", TTL, ["2001:db8::1"])?,
        RecordSet::parse("three.example.com", "TXT", TTL, ["proof"])?,
    ];
    with_provider(provider, async |internet, zones| {
        let zone = open_zone(zones).await?;
        internet.written();
        let named = zone.refusals(&created(&sets)).await?.into_iter().map(|error| match error {
            DnsError::Unsupported { key, .. } => Ok(key.to_string()),
            error => Err(error),
        });
        assert_eq!(named.collect::<Result<BTreeSet<_>, _>>()?, refused.iter().map(ToString::to_string).collect());
        assert_eq!(internet.written(), 0);
        Ok(())
    })
}

#[test]
fn cloudflare_proxies_nothing_for_a_zone_its_parent_does_not_name_yet() -> Outcome {
    let sets = [("www.moving.example", Ttl::Automatic), ("shop.moving.example", Ttl::Proxied)].try_map(|(name, ttl)| address(name, ttl, "192.0.2.1"))?;
    with_provider(Provider::Cloudflare, async |_, zones| {
        let pending = ZoneClient::open(Arc::clone(zones), "moving.example", Some("new")).await?;
        let refused = pending.refusals(&created(&sets)).await?;
        assert_matches!(refused.as_slice(), [DnsError::Unsupported { key, reason: Unsupported::Proxy, .. }] if key == sets[1].key(), "visitors would get the address behind the proxy");
        Ok(())
    })
}

// --- [CONTENTS]

#[rstest]
fn a_zone_names_every_record_beside_ours_or_fails(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, async |internet, zones| {
        assert_eq!(beside(&open_zone(zones).await?, &BTreeSet::new()).await?, BTreeSet::new(), "a zone nobody wrote to holds nothing of anybody");
        let zone = ZoneClient::open(Arc::clone(zones), OTHER, None).await?;
        let known = (0..200).map(|number| address(&format!("host-{number}.{OTHER}"), TTL, "203.0.113.7")).collect::<Result<Vec<_>, _>>()?;
        let others = [(OTHER, "TXT", "theirs"), ("team.example.org", "NS", "ns1.example.net"), ("host-7.example.org", "TXT", "theirs")];
        let others = others.try_map(|(name, kind, value)| RecordSet::parse(name, kind, TTL, [value]))?;
        write_records(&zone, &[known.as_slice(), &others].concat()).await?;
        let known = known.iter().map(|set| set.key().clone()).collect::<BTreeSet<_>>();
        let others = others.iter().map(|set| Ok(set.key().clone())).chain(["0/25.example.org. A".parse::<RecordKey>()]).collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!(beside(&zone, &known).await?, others, "{OTHER} beside the records we know");
        for &(fault, loss) in internet.misreads() {
            let failed = async |line: &Arc<_>| {
                let answer = internet.losing(line, loss, beside(&zone, &known)).await;
                assert_eq!(answer.unwrap_or_else(|_| others.clone()), others, "{line} {loss}, and the zone answers without all it holds");
                Ok(())
            };
            swept(fault, failed).await?;
        }
        Ok(())
    })
}

#[rstest]
#[case::azure(Provider::Azure, OTHER, None, Content::Alias { target: "/subscriptions/prod/resourceGroups/theirs/providers/Microsoft.Network/publicIPAddresses/theirs".to_owned() })]
#[case::cloudflare(Provider::Cloudflare, OTHER, None, Content::Managed)]
#[case::google_policy(Provider::Google, OTHER, None, Content::Routed { policies: vec!["geo".to_owned()] })]
#[case::google_alias(Provider::Google, "aliased.example", Some("aliased"), Content::Alias { target: "balancer.example.net.".to_owned() })]
fn a_record_only_its_supplier_can_answer_says_what_it_is(#[case] provider: Provider, #[case] domain: &str, #[case] id: Option<&str>, #[case] content: Content) -> Outcome {
    with_provider(provider, async |_, zones| {
        let rows = ZoneClient::open(Arc::clone(zones), domain, id).await?.contents().await?;
        assert_eq!(rows.iter().map(|row| &row.observed.content).collect_vec(), [&content]);
        assert_matches!(rows.iter().map(|row| row.observed.set()).collect_vec().as_slice(), [Err(DnsError::Refused { .. })]);
        Ok(())
    })
}

#[test]
fn a_record_of_an_unknown_type_is_named_as_its_supplier_names_it() -> Outcome {
    with_provider(Provider::Digitalocean, async |_, zones| {
        let rows = ZoneClient::open(Arc::clone(zones), "later.example", None).await?.contents().await?;
        let refusals = rows.iter().filter_map(|row| row.observed.set().err()).map(|error| error.to_string()).collect_vec();
        assert_eq!(refusals, ["could not read www.later.example.: its type FUTURE is unknown here"]);
        Ok(())
    })
}

#[rstest]
fn a_value_is_kept_in_the_form_of_its_supplier_or_refused(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, async |internet, zones| {
        for (name, kind, value, refusing) in FORMS {
            internet.reset().await?;
            let zone = open_zone(zones).await?;
            let set = RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, TTL, [value])?;
            match zone.check(&set) {
                Err(DnsError::Unsupported { .. }) if refusing.contains(&provider) => (),
                accepted => {
                    accepted.map_err(|error| format!("{provider} and {kind} {value}: {error}"))?;
                    assert!(!refusing.contains(&provider), "{provider} takes {kind} {value}");
                    write_records(&zone, from_ref(&set)).await?;
                    assert_eq!(held(&zone).await?, BTreeSet::from([set]), "{provider} keeps {kind} {value}");
                }
            }
        }
        Ok(())
    })
}

// --- [CHANGES]

#[test]
fn cloud_dns_uses_project_quotas_without_splitting_a_name() -> Outcome {
    with_provider(Provider::Google, async |internet, zones| {
        let zone = open_zone(zones).await?;
        let host = "z.example.com";
        let sets =
            [address("a.example.com", TTL, "192.0.2.1")?, address(host, TTL, "192.0.2.1")?, RecordSet::parse(host, "AAAA", TTL, ["2001:db8::1"])?, RecordSet::parse(host, "TXT", TTL, ["proof"])?];
        internet.written();
        assert_matches!(write_records(&zone, &sets).await, Err(DnsError::Unsupported { key, .. }) if key.name == sets[1].key().name, "a single hostname exceeds the project's change limit");
        assert_eq!(internet.written(), 0, "the earlier name must remain unpublished too");
        let within_quota = &sets[..3];
        write_records(&zone, within_quota).await?;
        assert_eq!(internet.written(), 2, "two transactions hold them within the quota");
        assert_eq!(held(&zone).await?, within_quota.iter().cloned().collect(), "the second name has both families");
        Ok(())
    })
}

#[test]
fn cloudflare_refuses_a_ttl_before_it_takes_any_batch() -> Outcome {
    with_provider(Provider::Cloudflare, async |internet, zones| {
        let zone = open_zone(zones).await?;
        let sets = |shortest| {
            let others = (0..250).map(|host| address(&format!("host-{host:03}.{DOMAIN}"), TTL, "192.0.2.1"));
            others.chain([address("z.example.com", Ttl::Seconds(shortest), "192.0.2.1")]).collect::<Result<Vec<_>, _>>()
        };
        zone.check_ttl(Ttl::Seconds(30))?;
        let refused = write_records(&zone, &sets(30)?).await;
        assert_matches!(refused, Err(DnsError::Unsupported { key, source: Some(_), .. }) if key.to_string() == "z.example.com. A", "30 seconds need another plan");
        assert_eq!(held(&zone).await?, BTreeSet::new(), "no batch went before the refused one");
        internet.written();
        let accepted = sets(60)?;
        write_records(&zone, &accepted).await?;
        assert_eq!((internet.written(), held(&zone).await?), (2, accepted.into_iter().collect()), "251 records take two batches of 200 at most");
        Ok(())
    })
}

#[test]
fn azure_refuses_a_change_of_a_set_that_changed_since_it_was_read() -> Outcome {
    with_provider(Provider::Azure, async |_, zones| {
        let zone = open_zone(zones).await?;
        let [first, second, third] = ["192.0.2.1", "192.0.2.2", "192.0.2.3"].try_map(|value| address("www.example.com", TTL, value))?;
        write_records(&zone, from_ref(&first)).await?;
        let former = Publication::new(zone.zone().clone(), SHOP, [first]);
        let [early, late] = [former.clone().revised([second.clone()]), former.revised([third])];
        let (early, late) = (zone.changes(&early).await?, zone.changes(&late).await?);
        zone.send(&early, Some(SHOP)).await?;
        assert!(zone.send(&late, Some(SHOP)).await.is_err_and(|error| error.is_rejected()));
        assert_eq!(held(&zone).await?, BTreeSet::from([second]), "the change in between stands");
        Ok(())
    })
}

#[rstest]
fn the_ttl_of_the_apex_changes_without_its_records(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, async |internet, zones| {
        let zone = open_zone(zones).await?;
        let name_servers = async || -> Result<Vec<_>, DnsError> {
            let rows = zone.records(None).await?.into_iter().filter_map(|row| row.observed.content.set().cloned());
            Ok(rows.map(|set| (set.key().clone(), set.values().clone())).sorted().collect())
        };
        let (former, servers) = (zone.apex_ttls().await?, name_servers().await?);
        let desired = ApexTtls { name_servers: 300, start_of_authority: Some(900) };
        zone.set_apex_ttls(desired).await?;
        assert_eq!((zone.apex_ttls().await?, name_servers().await?), (desired, servers));
        internet.written();
        zone.set_apex_ttls(desired).await?;
        assert_eq!(internet.written(), 0, "nothing is left to change");
        zone.set_apex_ttls(former).await?;
        assert_eq!(zone.apex_ttls().await?, former);
        Ok(())
    })
}

// --- [REMOVAL]

#[test]
fn a_zone_goes_once_it_holds_no_records_and_signs_none() -> Outcome {
    with_provider(Provider::Google, async |_, zones| {
        let open = async |id: &str| ZoneClient::open(Arc::clone(zones), &format!("{id}.example"), Some(id)).await;
        let delete = async |zone: &ZoneClient| zones.delete(zone.zone(), SHOP).await.map_err(|error| error.refusal());
        assert_matches!(delete(&open("signed").await?).await, Err(Some(Refusal::State(_))), "resolvers that validate still ask for its keys");
        let zone = open("inside").await?;
        let set = address("host.inside.example", TTL, "192.0.2.7")?;
        write_records(&zone, from_ref(&set)).await?;
        assert_matches!(delete(&zone).await, Err(Some(Refusal::State(_))), "somebody still uses {set:?}");
        let withdrawn = Publication::new(zone.zone().clone(), SHOP, [set]).revised([]);
        zone.send(&zone.changes(&withdrawn).await?, Some(SHOP)).await?;
        assert_matches!(delete(&zone).await, Ok(_));
        assert!(zones.find(Lookup::Id("inside")).await?.is_none());
        Ok(())
    })
}
