use core::{assert_matches, cell::Cell, net::IpAddr, ops::Range, slice::from_ref, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use hickory_resolver::proto::rr::rdata::{CNAME, MX, NS, PTR, SRV, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use proptest::{option, prop_oneof};
use reqwest::Method;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, Observation, Owner, Progress, Provider, ProviderError, Refusal, Supplier, azure, cloudflare, digitalocean, google};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, connected, converges, google_key, orders_once, swept};
use zirbana_dns::changes::{Record, RecordChange, RecordPlan};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, ZoneClient, ZoneProvider, zones::Zone};

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const OTHER: &str = "example.org";
const SHOP: Uuid = Uuid::from_u128(4);
const STRANGER: Uuid = Uuid::from_u128(5);
const TTL: Ttl = Ttl::Seconds(600);
const NOTE: &str = "moved in May";
const OURS: [&[&str]; 3] = [&["shop.example.net", DOMAIN], &["192.0.2.1", "192.0.2.2"], &["one"]];
const THEIRS: [&[&str]; 3] = [&["team.example.net"], &["198.51.100.1", "198.51.100.2"], &["other"]];

const TARGETED: [fn(Name) -> RData; 5] = [
    |target| RData::CNAME(CNAME(target)),
    |target| RData::NS(NS(target)),
    |target| RData::PTR(PTR(target)),
    |target| RData::MX(MX::new(10, target)),
    |target| RData::SRV(SRV::new(5, 60, 5_060, target)),
];
const STATED: [(RecordType, &str); 6] = [
    (RecordType::CAA, r#"0 issue "ca.example; \"a\"""#),
    (RecordType::CAA, r#"128 iodef "mailto:team@example.net""#),
    (RecordType::HTTPS, "1 . alpn=h2,h3 no-default-alpn port=8443"),
    (RecordType::SVCB, "16 svc.example.net. mandatory=port,alpn alpn=h2 port=8443"),
    (RecordType::SVCB, "7 svc.example.net. ipv4hint=192.0.2.1,192.0.2.2 ech=AAECAw== ipv6hint=2001:db8::1"),
    (RecordType::SVCB, "1 svc.example.net. key667=hello"),
];

fn with_provider(provider: Provider, run: impl FnOnce(&Internet, &Runtime, &Arc<dyn ZoneProvider>) -> Outcome) -> Outcome {
    let (shelf, connect): (Shelf, fn() -> Outcome<Arc<dyn ZoneProvider>>) = match provider {
        Provider::Azure => (
            Shelf::azure(|objects| {
                let zone = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/dnszones/example.org";
                let alias = json!({ "TTL": 3_600, "targetResource": { "id": "/subscriptions/prod/resourceGroups/theirs/providers/Microsoft.Network/publicIPAddresses/theirs" } });
                objects.stock("dnsZones", zone, &json!({ "id": format!("/{zone}"), "name": OTHER, "location": "global" }));
                objects.stock("A", &format!("{zone}/a/0/25"), &json!({ "id": format!("/{zone}/A/0%2F25"), "name": "0/25", "type": "Microsoft.Network/dnsZones/A", "etag": "1", "properties": alias }));
            }),
            || {
                let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
                Ok(Arc::new(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location::default() }))
            },
        ),
        Provider::Cloudflare => (
            Shelf::cloudflare(|objects| {
                objects.stock("zones", "zones/other", &json!({ "id": "other", "name": OTHER }));
                objects.stock("dns_records", "zones/other/dns_records/managed", &json!({ "id": "managed", "name": "0/25.example.org", "meta": { "read_only": true } }));
            }),
            || Ok(Arc::new(cloudflare::Account { client: cloudflare::Client::connect("token")?, id: None })),
        ),
        Provider::Google => (
            Shelf::google(|objects| {
                let quota = json!({ "rrsetAdditionsPerChange": 2, "rrsetDeletionsPerChange": 2, "totalRrdataSizePerChange": 100_000, "resourceRecordsPerRrset": 100 });
                objects.stock("projects", "dns/v1/projects/prod", &json!({ "quota": quota }));
                objects.stock("managedZones", "dns/v1/projects/prod/managedZones/inside", &json!({ "name": "inside", "id": "7001", "dnsName": "inside.example.", "visibility": "private" }));
                let zone = "dns/v1/projects/prod/managedZones/other";
                let policy = json!({ "geo": { "items": [{ "location": "europe-west1", "rrdatas": ["198.51.100.4"] }] } });
                objects.stock("managedZones", zone, &json!({ "name": "other", "id": "7000", "dnsName": "example.org." }));
                objects.stock("rrsets", &format!("{zone}/rrsets/0%2F25.example.org. A"), &json!({ "name": "0/25.example.org.", "type": "A", "ttl": 300, "routingPolicy": policy }));
            }),
            || {
                let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("prod")?))?;
                Ok(Arc::new(google::Project { client, id: "prod".to_owned(), location: Location::default() }))
            },
        ),
        _ => (
            Shelf::digitalocean(|objects| {
                objects.stock("domains", "domains/example.org", &json!({ "name": OTHER }));
                objects.stock("records", "domains/example.org/records/7000", &json!({ "id": 7_000, "name": "0/25", "type": "A", "data": "198.51.100.4" }));
            }),
            || Ok(Arc::new(digitalocean::Team::new(digitalocean::Client::connect("token")?, None))),
        ),
    };
    connected(shelf, |internet, runtime| run(internet, runtime, &runtime.block_on(async { connect() })?))
}

fn run_property<S: Strategy>(runtime: &Runtime, cases: u32, inputs: &S, law: impl AsyncFn(S::Value) -> Outcome) -> Outcome
where S::Value: 'static {
    Ok(TestRunner::new(Config { cases, ..Config::default() }).run(inputs, |input| runtime.block_on(law(input)).map_err(|error| TestCaseError::fail(error.to_string())))?)
}

fn names(labels: Range<usize>) -> impl Strategy<Value = Name> {
    vec(vec(any::<u8>(), 1..64), labels).prop_filter_map("a name", |labels| Name::from_labels(labels.into_iter().chain([b"example".to_vec(), b"com".to_vec()])).ok())
}

fn values() -> impl Strategy<Value = RData> {
    prop_oneof![
        any::<IpAddr>().prop_map(RData::from),
        select(&STATED[..]).prop_filter_map("a stated value", |(kind, text)| RData::try_from_str(kind, text).ok()),
        vec(vec(any::<u8>(), 0..6), 1..4).prop_filter_map("a text", |strings| TXT::try_new(strings.into_iter()).ok().map(RData::TXT)),
        (select(&TARGETED[..]), names(0..3)).prop_map(|(record, target)| record(target)),
    ]
}

fn record_sets(empty: u32, [aliases, addresses, texts]: [&'static [&'static str]; 3]) -> impl Strategy<Value = Vec<RecordSet>> {
    let at = |name: &'static str| {
        let set = |kind: &'static str, values: &'static [&'static str], most: usize| {
            let parsed = move |(chosen, seconds): (Vec<&'static str>, u32)| RecordSet::parse(name, kind, Ttl::Seconds(seconds), chosen).ok();
            (subsequence(values, 1..=most), select(vec![300, 600])).prop_filter_map("a record set", parsed)
        };
        let others = (option::of(set("A", addresses, addresses.len())), option::of(set("TXT", texts, texts.len())));
        prop_oneof![
            empty => Just(Vec::new()),
            1 => set("CNAME", aliases, 1).prop_map(|alias| vec![alias]),
            2 => others.prop_map(|(address, text)| address.into_iter().chain(text).collect::<Vec<_>>()),
        ]
    };
    (at("www.example.com"), at("*.example.com")).prop_map(|sets| <[_; 2]>::from(sets).concat())
}

async fn open_zone(zones: &Arc<dyn ZoneProvider>) -> Outcome<ZoneClient> {
    let id = zones.create(DOMAIN, SHOP).await?.id;
    Ok(ZoneClient::open(Arc::clone(zones), DOMAIN, id.as_deref()).await?)
}

fn publication(zone: &ZoneClient, previous: &[RecordSet], desired: &[RecordSet]) -> Publication { Publication::new(zone.zone().clone(), SHOP, previous.to_vec()).next(desired.to_vec()) }

async fn write_records(zone: &ZoneClient, sets: &[RecordSet], owner: Option<Uuid>) -> Outcome {
    let provider = zone.managed()?;
    let created = sets.iter().map(|set| RecordChange { key: set.key().clone(), previous: Vec::new(), desired: Some(set.clone()) }).collect_vec();
    provider.change(zone.zone(), &created, &[], owner.unwrap_or_default()).await?;
    if provider.provider() == Provider::Cloudflare {
        let client = cloudflare::Client::connect("token")?;
        let comment = owner.map_or_else(|| NOTE.to_owned(), |owner| Owner::inscribe(Some(NOTE), owner));
        let placed = zone.records(Some(&sets.iter().map(|set| set.key().clone()).collect())).await?;
        let patches = placed.iter().map(|row| json!({ "id": row.identity.id, "comment": comment })).collect_vec();
        client.write::<Value>(client.request(Method::POST, ["zones", &zone.zone().identity.id, "dns_records", "batch"])?.json(&json!({ "patches": patches }))).await?;
    }
    Ok(())
}

fn record_values<'set>(sets: impl IntoIterator<Item = &'set RecordSet>) -> Vec<(String, Ttl, RData)> {
    sets.into_iter().flat_map(|set| set.values().iter().map(|value| (set.key().to_string(), set.ttl(), value.clone()))).sorted().collect()
}

async fn apply_with_retries(
    internet: &Internet,
    zones: &Arc<dyn ZoneProvider>,
    stage: impl AsyncFn(&ZoneClient) -> Outcome,
    plan: impl AsyncFn(&ZoneClient, bool) -> Result<RecordPlan, DnsError>,
    want: Vec<(String, Ttl, RData)>,
) -> Outcome {
    let staged = async || {
        let zone = open_zone(zones).await?;
        stage(&zone).await?;
        Ok((zone, Cell::new(false)))
    };
    let identities = |rows: &[Observation<Record>], key: &RecordKey| {
        let is_noted = |row: &Observation<Record>| row.observed.native.as_str().is_some_and(|comment| comment.contains(NOTE));
        rows.iter().filter(|row| row.observed.key == *key).map(|row| (row.identity.id.clone(), is_noted(row))).collect::<BTreeSet<_>>()
    };
    let rows = async |zone: &ZoneClient| {
        let held = zone.records(None).await?.into_iter();
        Ok::<_, DnsError>(held.filter(|row| !row.observed.key.to_string().starts_with(DOMAIN)).collect_vec())
    };
    let run = async |(zone, is_sent): &(ZoneClient, Cell<bool>)| {
        let before = rows(zone).await?;
        let planned = plan(zone, is_sent.replace(true)).await?;
        zone.apply(&RecordPlan::deserialize(json!(planned))?).await?;
        let after = rows(zone).await?;
        assert_eq!(record_values(after.iter().filter_map(|row| row.observed.value.as_ref())), want, "{before:?} became {after:?}");
        for key in before.iter().map(|row| &row.observed.key).unique() {
            let (held, left) = (identities(&before, key), identities(&after, key));
            assert_eq!((&held & &left).len(), held.len().min(left.len()), "{key} keeps its rows and what the team wrote on them: {held:?} became {left:?}");
        }
        Ok(())
    };
    internet.reset().await?;
    let whole = staged().await?;
    internet.written();
    run(&whole).await?;
    if internet.written() == 0 { Ok(()) } else { converges(internet, staged, run, async |_| Ok(())).await }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ZONES]

#[rstest]
fn a_zone_is_ordered_once(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, |internet, runtime, zones| runtime.block_on(orders_once::<Zone, _>(internet, &**zones, async || Ok(()), |()| DOMAIN)))
}

#[test]
fn a_private_record_can_be_written_but_never_confirmed_in_public() -> Outcome {
    with_provider(Provider::Google, |_, runtime, zones| {
        runtime.block_on(async {
            let zone = ZoneClient::open(Arc::clone(zones), "inside.example", Some("inside")).await?;
            let desired = [RecordSet::parse("host.inside.example", "A", TTL, ["192.0.2.7"])?];
            let order = publication(&zone, &[], &desired);
            let operations = zone.publish(&order, false).await?;
            let error = zone.confirm(&order, &operations, Duration::from_secs(1)).await.err().ok_or("public resolvers cannot confirm private records")?;
            assert!(!error.is_rejected(), "a failure to confirm cannot mean the write was rejected");
            assert_eq!(zone.record_sets(&desired).await?.sets, desired);
            Ok(())
        })
    })
}

#[test]
fn a_cloudflare_zone_of_another_account_is_refused() -> Outcome {
    with_provider(Provider::Cloudflare, |_, runtime, _| {
        let read = |id: &str| -> Result<bool, ProviderError> {
            let account = cloudflare::Account { client: cloudflare::Client::connect("token")?, id: Some(id.to_owned()) };
            runtime.block_on(Supplier::<Zone>::find(&account, Lookup::Id("other"))).map(|found| found.is_some())
        };
        assert!(read("023e105f4ecef8ad9ca31a8372d0c353")?, "the zone is in the selected account");
        assert!(matches!(read("theirs").map_err(|error| error.refusal()), Err(Some(Refusal::Invalid(_)))), "a zone of another account is read as ours");
        Ok(())
    })
}

#[rstest]
fn a_zone_names_every_record_beside_ours_or_fails(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, |internet, runtime, zones| {
        runtime.block_on(async {
            assert_eq!(open_zone(zones).await?.other_records(&BTreeSet::new()).await?, BTreeSet::new(), "a zone nobody wrote to holds nothing of anybody");
            let zone = ZoneClient::open(Arc::clone(zones), OTHER, None).await?;
            let known = (0..200).map(|number| RecordSet::parse(&format!("host-{number}.{OTHER}"), "A", TTL, ["203.0.113.7"])).collect::<Result<Vec<_>, _>>()?;
            let others = [(OTHER, "TXT", "theirs"), ("team.example.org", "NS", "ns1.example.net"), ("host-7.example.org", "TXT", "theirs")];
            let others = others.into_iter().map(|(name, kind, value)| RecordSet::parse(name, kind, TTL, [value])).collect::<Result<Vec<_>, _>>()?;
            write_records(&zone, &[known.as_slice(), &others].concat(), Some(SHOP)).await?;
            let known = known.iter().map(|set| set.key().clone()).collect::<BTreeSet<_>>();
            let others = others.iter().map(|set| Ok(set.key().clone())).chain(["0/25.example.org. A".parse::<RecordKey>()]).collect::<Result<BTreeSet<_>, _>>()?;
            assert_eq!(zone.other_records(&known).await?, others, "{OTHER} beside the records we know");
            for &(fault, loss) in internet.misreads() {
                let failed = async |line: &Arc<_>| {
                    let answer = internet.losing(line, loss, zone.other_records(&known)).await;
                    assert_eq!(answer.unwrap_or_else(|_| others.clone()), others, "{line} {loss}, and the zone answers without all it holds");
                    Ok(())
                };
                swept(fault, failed).await?;
            }
            Ok(())
        })
    })
}

// --- [RECORDS]

#[test]
fn a_cloud_dns_ownership_change_has_a_receipt_for_its_zone() -> Outcome {
    with_provider(Provider::Google, |_, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            let operation = zones.mark(zone.zone(), Uuid::nil()).await?.ok_or("the zone update has no receipt")?;
            assert_matches!(zones.status(&operation).await?, Progress::Finished);
            Ok(())
        })
    })
}

#[test]
fn cloud_dns_uses_project_quotas_without_splitting_a_name() -> Outcome {
    with_provider(Provider::Google, |internet, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            let address = |name: &str| RecordSet::parse(name, "A", TTL, ["192.0.2.1"]);
            let host = "z.example.com";
            let changes = [address("a.example.com")?, address(host)?, RecordSet::parse(host, "AAAA", TTL, ["2001:db8::1"])?, RecordSet::parse(host, "TXT", TTL, ["proof"])?];
            internet.written();
            let oversized = zone.publish(&publication(&zone, &[], &changes), false).await;
            assert_matches!(oversized, Err(DnsError::Refused { .. }), "a single hostname exceeds the project's change limit");
            assert_eq!(internet.written(), 0, "the earlier name must remain unpublished too");
            let [first, second, third, _] = changes;
            let within_quota = [first, second, third];
            let receipts = zone.publish(&publication(&zone, &[], &within_quota), false).await?;
            assert_eq!(receipts.len(), 2, "one receipt for each of two transactions within quota");
            assert_eq!(record_values(&zone.record_sets(&within_quota).await?.sets), record_values(&within_quota), "the second name has both families");
            Ok(())
        })
    })
}

#[test]
fn free_zones_refuse_short_and_long_lifetimes_before_publication() -> Outcome {
    with_provider(Provider::Cloudflare, |_, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            for seconds in [30, 86_401] {
                assert_matches!(zone.check_ttl(Ttl::Seconds(seconds)), Err(DnsError::Refused { .. }));
            }
            zone.check_ttl(Ttl::Seconds(60))?;
            zone.check_ttl(Ttl::Seconds(86_400))?;
            Ok(())
        })
    })
}

#[test]
fn a_proxy_cannot_leave_the_other_address_family_direct() -> Outcome {
    with_provider(Provider::Cloudflare, |internet, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            let host = "www.example.com";
            let direct = RecordSet::parse(host, "AAAA", TTL, ["2001:db8::1"])?;
            let proxy = RecordSet::parse(host, "A", TTL, ["192.0.2.1"])?.proxied()?;
            write_records(&zone, from_ref(&direct), Some(STRANGER)).await?;
            internet.written();
            let request = publication(&zone, &[], &[proxy]);
            assert_matches!(zone.plan(&request, false).await, Err(DnsError::Refused { .. }), "proxying IPv4 would also proxy the other owner's IPv6 address");
            assert_eq!(internet.written(), 0, "the other owner's route remains direct");
            Ok(())
        })
    })
}

#[test]
fn an_expired_settlement_leaves_the_previous_address_serving() -> Outcome {
    with_provider(Provider::Cloudflare, |internet, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            let address = |ip| RecordSet::parse("www.example.com", "A", TTL, [ip]);
            let previous = [address("192.0.2.1")?];
            let desired = [address("192.0.2.2")?];
            zone.publish(&publication(&zone, &[], &previous), false).await?;
            let plan = zone.plan(&publication(&zone, &previous, &desired), false).await?;
            internet.written();
            assert_matches!(zone.settle(&plan, Duration::ZERO).await, Err(DnsError::Refused { subject, .. }) if subject == DOMAIN);
            assert_eq!(zone.record_sets(&desired).await?.sets, previous);
            assert_eq!(internet.written(), 0);
            Ok(())
        })
    })
}

#[test]
fn resuming_a_published_tunnel_detects_a_retargeted_proxy() -> Outcome {
    with_provider(Provider::Cloudflare, |_, runtime, zones| {
        runtime.block_on(async {
            let zone = open_zone(zones).await?;
            let tunnel = |target| RecordSet::parse("www.example.com", "CNAME", Ttl::Automatic, [target])?.proxied();
            let first = [tunnel("one.example.net.")?];
            let second = [tunnel("two.example.net.")?];
            let sent = publication(&zone, &[], &first);
            zone.publish(&sent, false).await?;
            let resumed = zone.plan(&sent, true).await?;
            zone.publish(&publication(&zone, &first, &second), false).await?;
            assert_matches!(zone.apply(&resumed).await, Err(DnsError::Stale(_)));
            assert_eq!(zone.record_sets(&first).await?.sets, second);
            Ok(())
        })
    })
}

#[rstest]
fn a_set_written_in_the_form_of_its_provider_reads_back_as_itself(#[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider) -> Outcome {
    with_provider(provider, |internet, runtime, zones| {
        let kept = async |(name, value, proxies): (Name, RData, bool)| {
            let kind = value.record_type();
            let set = RecordSet::new(name, TTL, [value])?;
            let set = if proxies && [RecordType::A, RecordType::AAAA, RecordType::CNAME].contains(&kind) { set.proxied()? } else { set };
            let is_partly_served = [RecordType::HTTPS, RecordType::PTR, RecordType::SVCB, RecordType::TXT].contains(&kind);
            let is_optional = provider != Provider::Cloudflare && (set.is_proxied() || provider != Provider::Google && is_partly_served);
            assert_eq!(RecordSet::deserialize(json!(set))?, set, "it comes back from storage");
            internet.reset().await?;
            let zone = open_zone(zones).await?;
            internet.written();
            let applied = async { zone.apply(&zone.plan(&publication(&zone, &[], from_ref(&set)), false).await?).await };
            match applied.await {
                Err(error) if is_optional && error.is_rejected() => assert_eq!(internet.written(), 0, "{set:?} is refused before a write"),
                applied => {
                    applied?;
                    assert_eq!(zone.plan(&publication(&zone, from_ref(&set), from_ref(&set)), false).await?.changes(), [], "{set:?}");
                }
            }
            Ok(())
        };
        run_property(runtime, Config::default().cases, &(names(1..3), values(), any::<bool>()), kept)
    })
}

#[rstest]
#[case::azure(Provider::Azure, &[Some(STRANGER)])]
#[case::cloudflare(Provider::Cloudflare, &[Some(STRANGER), None])]
#[case::digitalocean(Provider::Digitalocean, &[None])]
#[case::google(Provider::Google, &[None])]
fn a_plan_changes_our_rows_alone_or_refuses_a_key_another_holds(#[case] provider: Provider, #[case] marks: &'static [Option<Uuid>]) -> Outcome {
    let inputs = (select(marks), record_sets(1, OURS), record_sets(1, OURS), record_sets(9, THEIRS), option::weighted(0.6, any::<bool>()));
    let shares_name = |held: &RecordKey, key: &RecordKey| held.name == key.name && (held.kind == key.kind || [held.kind, key.kind].contains(&RecordType::CNAME));
    with_provider(provider, |internet, runtime, zones| {
        let published = async |(mark, previous, desired, others, twin): (Option<Uuid>, Vec<RecordSet>, Vec<RecordSet>, Vec<RecordSet>, Option<bool>)| {
            let strangers = twin.map_or(others, |wants_the_same| if wants_the_same { desired.clone() } else { previous.clone() });
            let is_recorded = |held: &RecordSet| mark.is_none() && previous.iter().any(|set| (set.key(), set.ttl()) == (held.key(), held.ttl()) && held.values().is_subset(set.values()));
            let foreign = strangers.iter().filter(|held| !is_recorded(held)).collect_vec();
            let is_wanted = |key: &RecordKey| desired.iter().any(|set| set.key() == key);
            let is_taken = |key: &&RecordKey| foreign.iter().any(|held| shares_name(held.key(), key) && (held.key() == *key || is_wanted(key)));
            let taken = previous.iter().chain(&desired).map(RecordSet::key).filter(is_taken).map(ToString::to_string).collect::<BTreeSet<_>>();
            let ours = previous.iter().filter(|set| !strangers.iter().any(|held| shares_name(held.key(), set.key()))).cloned().collect_vec();
            let stage = async |zone: &ZoneClient| {
                write_records(zone, &strangers, mark).await?;
                write_records(zone, &ours, Some(SHOP)).await
            };
            let plan = async |zone: &ZoneClient, resumed| zone.plan(&publication(zone, &previous, &desired), resumed).await;
            if taken.is_empty() {
                return apply_with_retries(internet, zones, stage, plan, record_values(foreign.into_iter().chain(&desired))).await;
            }
            internet.reset().await?;
            let zone = open_zone(zones).await?;
            stage(&zone).await?;
            for resumed in [false, mark.is_some() || provider == Provider::Cloudflare] {
                let refused = plan(&zone, resumed).await.map(|plan| plan.changes().to_vec());
                let names_one = |subject: &str| taken.iter().any(|key| subject.starts_with(key));
                assert!(matches!(&refused, Err(DnsError::Refused { subject, .. }) if names_one(subject)), "resumed: {resumed}, others hold {taken:?} and the plan is {refused:?}");
            }
            Ok(())
        };
        run_property(runtime, Config::default().cases / 8, &inputs, published)
    })
}

#[rstest]
#[case::a_ttl_of_two_addresses(300, "A", &["192.0.2.1", "192.0.2.2"])]
#[case::another_address_family(600, "AAAA", &["2001:db8::1"])]
fn a_failed_write_tells_what_stands_and_is_finished_or_withdrawn(#[case] seconds: u32, #[case] kind: &str, #[case] values: &[&str], #[values(false, true)] is_withdrawn: bool) -> Outcome {
    let previous = RecordSet::parse("www.example.com", "A", Ttl::Seconds(seconds), ["192.0.2.1", "192.0.2.2"])?;
    let desired = RecordSet::parse("www.example.com", kind, TTL, values.iter().copied())?;
    with_provider(Provider::Digitalocean, |internet, runtime, zones| {
        let served = async |zone: &ZoneClient| {
            let rows = zone.records(None).await?.into_iter().filter(|row| row.observed.key.name == previous.key().name);
            Ok::<_, DnsError>(record_values(rows.filter_map(|row| row.observed.value).collect_vec().iter()))
        };
        let (before, after) = (record_values([&previous]), record_values([&desired]));
        runtime.block_on(async {
            for &(fault, loss) in internet.misreads() {
                let cut = async |line: &Arc<_>| {
                    internet.reset().await?;
                    let zone = open_zone(zones).await?;
                    write_records(&zone, from_ref(&previous), Some(SHOP)).await?;
                    let planned = publication(&zone, from_ref(&previous), from_ref(&desired));
                    let answer = internet.losing_writes(line, loss, zone.publish(&planned, false)).await;
                    let now = served(&zone).await?;
                    let is_told = match &answer {
                        Ok(_) => now == after,
                        Err(DnsError::Partial { .. }) => now != before && now != after,
                        Err(error) => now == before && !matches!(error, DnsError::Stale(_)),
                    };
                    assert!(is_told && !now.is_empty(), "{line} {loss} is told as {answer:?} and leaves {now:?}");
                    let plan = zone.plan(&planned, true).await?;
                    let replaced = record_values(plan.changes().iter().flat_map(|change| &change.previous));
                    assert!(replaced.iter().all(|held| now.contains(held)), "{line} {loss} leaves {now:?}, and the plan replaces {replaced:?}");
                    assert_eq!(plan.is_begun(), now != before, "{line} {loss} leaves {now:?}");
                    let (next, left) = if is_withdrawn { (planned.withdrawn(), Vec::new()) } else { (planned, after.clone()) };
                    zone.publish(&next, true).await?;
                    assert_eq!(served(&zone).await?, left, "{line} {loss}, and the next run ends it, withdrawn: {is_withdrawn}");
                    Ok(())
                };
                swept(fault, cut).await?;
            }
            Ok(())
        })
    })
}

#[rstest]
fn addresses_of_two_lifetimes_are_taken_over_as_one_set(#[values(Provider::Cloudflare, Provider::Digitalocean)] provider: Provider) -> Outcome {
    let set = |seconds, values: &[&str]| RecordSet::parse("www.example.com", "A", Ttl::Seconds(seconds), values.iter().copied());
    let (held, desired) = ([set(300, &["192.0.2.1"])?, set(600, &["192.0.2.2"])?], set(600, &["192.0.2.1", "192.0.2.2"])?);
    with_provider(provider, |internet, runtime, zones| {
        let stage = async |zone: &ZoneClient| write_records(zone, &held, None).await;
        let plan = async |zone: &ZoneClient, resumed| zone.plan(&publication(zone, &held, from_ref(&desired)), resumed).await;
        runtime.block_on(apply_with_retries(internet, zones, stage, plan, record_values([&desired])))
    })
}

#[rstest]
fn a_proof_of_two_lifetimes_is_taken_back_whole(#[values(Provider::Cloudflare, Provider::Digitalocean)] provider: Provider) -> Outcome {
    let set = |seconds, values: &[&str]| RecordSet::parse("_acme-challenge.example.com", "TXT", Ttl::Seconds(seconds), values.iter().copied());
    let (proof, held, other) = (set(120, &["abc", "def"])?, [set(120, &["abc"])?, set(300, &["def"])?], set(300, &["other"])?);
    with_provider(provider, |internet, runtime, zones| {
        let stage = async |zone: &ZoneClient| {
            write_records(zone, from_ref(&other), Some(STRANGER)).await?;
            write_records(zone, &held, Some(SHOP)).await
        };
        runtime.block_on(async {
            let staged = open_zone(zones).await?;
            stage(&staged).await?;
            let taken = staged.clean_up_challenge(SHOP, &proof).await?.publication().clone().settled(Timestamp::UNIX_EPOCH);
            assert_eq!(taken.cached_until(), Some(Timestamp::UNIX_EPOCH + held[1].ttl().lifetime()), "resolvers keep each value as long as its own TTL");
            apply_with_retries(internet, zones, stage, async |client, _| client.clean_up_challenge(SHOP, &proof).await, record_values([&other])).await
        })
    })
}

#[rstest]
fn a_challenge_adds_its_proof_beside_held_text_and_takes_back_no_other(
    #[values(Provider::Azure, Provider::Cloudflare, Provider::Digitalocean, Provider::Google)] provider: Provider,
    #[values(&[], &["other"], &[r#""a" "bc""#, "other"])] held: &[&str],
) -> Outcome {
    let set = |ttl, values: &[&str]| RecordSet::parse("_acme-challenge.example.com", "TXT", ttl, values.iter().copied());
    let (proof, before) = (set(Ttl::Seconds(120), &["abc"])?, if held.is_empty() { Vec::new() } else { vec![set(TTL, held)?] });
    let both = set(before.first().map_or(proof.ttl(), RecordSet::ttl), &[held, &["abc"]].concat())?;
    with_provider(provider, |internet, runtime, zones| {
        let stage = async |zone: &ZoneClient| write_records(zone, &before, Some(STRANGER)).await;
        let presented = async |zone: &ZoneClient| {
            stage(zone).await?;
            Ok(zone.apply(&zone.present_challenge(SHOP, &proof, false).await?).await.map(drop)?)
        };
        runtime.block_on(async {
            apply_with_retries(internet, zones, &stage, async |zone, resumed| zone.present_challenge(SHOP, &proof, resumed).await, record_values([&both])).await?;
            apply_with_retries(internet, zones, presented, async |zone, _| zone.clean_up_challenge(SHOP, &proof).await, record_values(&before)).await
        })
    })
}
