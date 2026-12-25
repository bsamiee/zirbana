use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::assert_matches;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use hickory_resolver::proto::ProtoError;
use hickory_resolver::proto::rr::rdata::svcb::{SvcParamKey, SvcParamValue};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::BinEncodable;
use hickory_resolver::proto::serialize::txt::ParseError;
use itertools::Itertools;
use rstest::rstest;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Discovery, Observation, Operation, Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_dns::{DnsError, Publication};
use zirbana_dns::changes::{Capabilities, Record, RecordChange, RecordPlan};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient, ZoneProvider};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "www.example.com.";
const SHOP: Uuid = Uuid::from_u128(4);
const TTL: Ttl = Ttl::Seconds(300);
const EAST: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const WEST: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
const IPV6: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
const MAPPED: IpAddr = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Dns(#[from] DnsError),
    #[error(transparent)]
    Protocol(#[from] ProtoError),
    #[error(transparent)]
    Storage(#[from] serde_json::Error),
    #[error("record has no address: {0}")]
    Address(Box<RData>),
}

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
struct Authority(Vec<RecordSet>);

const READ_ONLY: Refusal = Refusal::Unsupported("read-only zone");

#[async_trait]
impl Scope for Authority {
    fn provider(&self) -> Provider { Provider::Cloudflare }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }
}

#[async_trait]
impl Supplier<Zone> for Authority {
    fn list(&self) -> Discovery<'_, Zone> { stream::empty().boxed() }
}

#[async_trait]
impl ZoneProvider for Authority {
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    fn serving<'zones>(&'zones self, name: &'zones str) -> Discovery<'zones, Zone> {
        let zone = Zone { domain: name.to_owned(), provider: None, account: None, status: None, visibility: None, name_servers: BTreeSet::new() };
        stream::iter([Ok(Observation::new(name, name, None, true, zone))]).boxed()
    }

    async fn records(&self, _: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let held = self.0.iter().filter(|set| keys.is_none_or(|keys| keys.contains(set.key())));
        Ok(held.map(|set| Record::observe(set.key().clone(), None, Some(Ok(set.clone())), Value::Null)).collect())
    }

    async fn change(&self, zone: &Observation<Zone>, _: &[RecordChange], _: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        Err(self.provider().refuse(&zone.identity.id, READ_ONLY).into())
    }
}

fn reload<T: Serialize + DeserializeOwned>(value: &T) -> serde_json::Result<T> { T::deserialize(serde_json::to_value(value)?) }

#[track_caller]
fn published(set: &RecordSet, ttl: Ttl, proxied: bool) -> serde_json::Result<RecordSet> {
    let stored = reload(set)?;
    assert_eq!((&stored, set.ttl(), set.is_proxied()), (set, ttl, proxied), "publication of {set:?}");
    Ok(stored)
}

fn document(kind: RecordType, ttl: Ttl, proxied: bool, values: &[&str]) -> Value {
    let seconds = match ttl {
        Ttl::Automatic => json!({}),
        Ttl::Seconds(seconds) => json!({"ttl": seconds}),
    };
    let flag = if proxied { json!({"proxied": true}) } else { json!({}) };
    let parts = [json!({"name": OWNER, "type": kind, "values": values}), seconds, flag];
    parts.into_iter().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None }).flatten().collect()
}

fn binding(name: Name) -> SVCB { SVCB::new(7, name, vec![(SvcParamKey::Port, SvcParamValue::Port(8443))]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONSTRUCTION]

#[rstest]
#[case::empty(&[], &[])]
#[case::ipv4(&[WEST, EAST, WEST], &[(RecordType::A, [EAST, WEST].as_slice())])]
#[case::mapped_ipv4_is_ipv6(&[MAPPED], &[(RecordType::AAAA, [MAPPED].as_slice())])]
#[case::both_families(&[WEST, IPV6, EAST, MAPPED, WEST, IPV6], &[(RecordType::A, [EAST, WEST].as_slice()), (RecordType::AAAA, &[MAPPED, IPV6])])]
fn distinct_addresses_are_published_by_family(#[case] addresses: &[IpAddr], #[case] families: &[(RecordType, &[IpAddr])]) -> Result<(), Failure> {
    let family = |set: RecordSet| {
        let stored = published(&set, TTL, false)?;
        let ips = stored.values().iter().map(|data| data.ip_addr().ok_or_else(|| Failure::Address(Box::new(data.clone())))).collect::<Result<Vec<_>, _>>()?;
        Ok((stored.key().name.to_ascii(), stored.key().kind, ips.into_iter().sorted().collect_vec()))
    };
    let sets = RecordSet::addresses("WWW.Example.COM", TTL, addresses.iter().copied())?;
    let got = sets.into_iter().map(family).collect::<Result<Vec<_>, Failure>>()?;
    let want = families.iter().map(|&(kind, ips)| (OWNER.to_owned(), kind, ips.to_vec())).collect_vec();
    assert_eq!(got.into_iter().sorted().collect_vec(), want, "{addresses:?}");
    Ok(())
}

#[rstest]
#[case::addresses("A", &["198.51.100.7", "192.0.2.1", "198.51.100.7"], &[b"\xc0\x00\x02\x01".as_slice(), b"\xc6\x33\x64\x07"])]
#[case::ipv6_spellings("AAAA", &["2001:DB8:0:0:0:0:0:1", "2001:db8::1"], &[b"\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01".as_slice()])]
#[case::one_alias("CNAME", &["Edge.Example.NET", "edge.example.net."], &[b"\x04edge\x07example\x03net\0".as_slice()])]
#[case::multiple_pointers("PTR", &["A.Example.", "b.example.", "a.example."], &[b"\x01a\x07example\0".as_slice(), b"\x01b\x07example\0"])]
#[case::mail_preferences("MX", &["20 mail.example.", "10 Mail.Example.", "10 mail.example."], &[b"\0\x0a\x04mail\x07example\0".as_slice(), b"\0\x14\x04mail\x07example\0"])]
#[case::text_case("TXT", &[r#""Token""#, r#""token""#, r#""Token""#], &[b"\x05Token".as_slice(), b"\x05token"])]
#[case::text_chunks("TXT", &[r#""abc""#, r#""a" "bc""#, r#""ab" "c""#], &[b"\x01a\x02bc".as_slice(), b"\x02ab\x01c", b"\x03abc"])]
#[case::empty_character_string_and_octets("TXT", &[r#""""#, r#""\000\255""#], &[b"\0".as_slice(), b"\x02\0\xff"])]
#[case::issuer_tag("CAA", &[r#"0 ISSUE "Ca.example""#, r#"0 issue "Ca.example""#], &[b"\0\x05issueCa.example".as_slice()])]
#[case::service_parameters("HTTPS", &["1 Svc.Example. port=8443", "1 svc.example. port=8443"], &[b"\0\x01\x03svc\x07example\0\0\x03\0\x02\x20\xfb".as_slice()])]
fn presentation_text_is_published_as_distinct_dns_octets(#[case] kind: &str, #[case] inputs: &[&str], #[case] expected: &[&[u8]]) -> Result<(), Failure> {
    let set = RecordSet::parse("WWW.Example.COM", kind, TTL, inputs.iter().copied())?;
    let stored = published(&set, TTL, false)?;
    let octets = stored.values().iter().map(BinEncodable::to_bytes).collect::<Result<Vec<_>, _>>()?;
    assert_eq!((stored.key().name.to_ascii(), stored.key().kind.to_string()), (OWNER.to_owned(), kind.to_owned()), "{kind} {inputs:?}");
    assert_eq!(octets.into_iter().sorted().collect_vec(), expected, "{kind} {inputs:?}");
    Ok(())
}

// --- [PERSISTENCE]

#[rstest]
#[case::wildcard("*.Example.COM", "*.example.com.")]
#[case::challenge("_acme-challenge.example.com.", "_acme-challenge.example.com.")]
#[case::idn("WWW.xn--bcher-kva.example", "www.xn--bcher-kva.example.")]
#[case::selector("k1_a._domainkey.xn--bcher-kva.example", "k1_a._domainkey.xn--bcher-kva.example.")]
#[case::escaped_separator(r"us\.East.xn--bcher-kva.example", r"us\.east.xn--bcher-kva.example.")]
fn stored_owners_keep_absolute_label_boundaries(#[case] owner: &str, #[case] expected: &str) -> Result<(), Failure> {
    let set = RecordSet::parse(owner, "TXT", TTL, ["proof"])?;
    let stored = published(&set, TTL, false)?;
    assert_eq!([&set, &stored].map(|set| set.key().name.to_ascii()), [expected, expected], "{owner}");
    Ok(())
}

#[rstest]
#[case::alias(RecordType::CNAME, |name| RData::CNAME(CNAME(name)))]
#[case::nameserver(RecordType::NS, |name| RData::NS(NS(name)))]
#[case::pointer(RecordType::PTR, |name| RData::PTR(PTR(name)))]
#[case::mail(RecordType::MX, |name| RData::MX(MX::new(17, name)))]
#[case::service(RecordType::SRV, |name| RData::SRV(SRV::new(5, 37, 5060, name)))]
#[case::binding(RecordType::SVCB, |name| RData::SVCB(binding(name)))]
#[case::https(RecordType::HTTPS, |name| RData::HTTPS(HTTPS(binding(name))))]
fn typed_targets_survive_storage(#[case] kind: RecordType, #[case] record: fn(Name) -> RData) -> Result<(), Failure> {
    let value = record(Name::from_ascii("EU_West.XN--BCHER-KVA.Example")?);
    let set = RecordSet::new(Name::from_ascii(OWNER)?, TTL, [value])?;
    let stored = published(&set, TTL, false)?;
    let want = record(Name::from_ascii("eu_west.xn--bcher-kva.example.")?);
    assert_eq!(stored.key().kind, kind, "{kind}");
    assert_eq!(stored.values().iter().map(BinEncodable::to_bytes).collect::<Result<Vec<_>, _>>()?, [want.to_bytes()?], "{kind}");
    Ok(())
}

#[rstest]
#[case::selector("k1_a._domainkey.xn--bcher-kva.example.", "my_host.xn--maana-pta.example.", "k1_a._domainkey.xn--bcher-kva.example.", "my_host.xn--maana-pta.example.")]
#[case::unicode("www.bücher.example.", "edge.mañana.example.", "www.xn--bcher-kva.example.", "edge.xn--maana-pta.example.")]
fn a_saved_plan_preserves_keys_observations_changes_and_provider_data(#[case] owner: &str, #[case] target: &str, #[case] ascii_owner: &str, #[case] ascii_target: &str) -> Result<(), Failure> {
    let plan = |name: &str, destination: &str| {
        let key = format!("{name} CNAME");
        let previous = json!({"name": name, "type": "CNAME", "ttl": 91, "values": ["old.example.net."]});
        let desired = json!({"name": name, "type": "CNAME", "values": [destination], "proxied": true});
        let native = json!({"name": "k1_a.bücher.example.", "CNAME": "raw.bücher.example."});
        let identity = json!({"id": "row-4", "immutable": "row-4"});
        let zone = json!({"domain": "xn--bcher-kva.example", "nameServers": [], "visibility": "public", "provider": null, "account": "acct", "status": null});
        let zone = json!({"identity": {"id": "zone-4", "immutable": "zone-4"}, "location": {}, "ready": true, "observed": zone});
        json!({
            "publication": {"zone": zone, "owner": SHOP, "previous": [previous], "desired": [desired], "cached": []},
            "expected": [{"identity": identity, "location": {}, "owner": SHOP, "ready": true, "observed": {"key": key, "value": previous, "native": native}}],
            "changes": [{"Update": {"previous": previous, "desired": desired}}]
        })
    };
    let stored = reload(&RecordPlan::deserialize(plan(owner, target))?)?;
    assert_eq!(serde_json::to_value(stored)?, plan(ascii_owner, ascii_target), "{owner} -> {target}");
    Ok(())
}

#[tokio::test]
async fn a_saved_challenge_adds_its_proof_beside_existing_txt_chunks_at_the_held_ttl() -> Result<(), Failure> {
    let name = "_acme-challenge.store_eu.xn--bcher-kva.example.";
    let previous = RecordSet::parse(name, "TXT", Ttl::Seconds(91), [r#""a" "bc""#])?;
    let proof = RecordSet::parse(name, "TXT", TTL, ["abc"])?;
    let zone = ZoneClient::open(Arc::new(Authority(vec![previous.clone()])), "xn--bcher-kva.example", None).await?;
    let saved = reload(&zone.present_challenge(SHOP, &proof, false).await?)?;
    let desired = RecordSet::parse(name, "TXT", Ttl::Seconds(91), [r#""a" "bc""#, "abc"])?;
    assert_eq!(saved.changes(), [RecordChange::Update { previous, desired }], "{name}");
    Ok(())
}

#[rstest]
#[case::resumed(true, "192.0.2.1", true)]
#[case::first_attempt(false, "192.0.2.1", false)]
#[case::beside_an_unknown_address(true, "203.0.113.9", false)]
#[tokio::test]
async fn a_change_interrupted_between_two_ttls_goes_on_over_its_own_addresses(#[case] resumed: bool, #[case] moved: &str, #[case] goes_on: bool) -> Result<(), Failure> {
    let addresses = |ttl, values: &[&str]| RecordSet::parse(OWNER, "A", Ttl::Seconds(ttl), values.iter().copied());
    let (previous, desired) = (addresses(300, &["192.0.2.1", "198.51.100.7"])?, addresses(600, &["192.0.2.1", "198.51.100.7"])?);
    let held = Authority(vec![addresses(600, &[moved])?, addresses(300, &["198.51.100.7"])?]);
    let zone = ZoneClient::open(Arc::new(held), "example.com", None).await?;
    let publication = Publication { previous: vec![previous], ..Publication::new(zone.zone().clone(), SHOP, vec![desired.clone()]) };
    let planned = zone.plan(&publication, resumed).await;
    let remaining = planned.map(|plan| plan.changes().iter().map(|change| change.desired().cloned()).collect::<Vec<_>>()).map_err(|error| error.to_string());
    let foreign = || format!("{OWNER} A is refused: another owner holds it or changed it");
    assert_eq!(remaining, goes_on.then(|| vec![Some(desired)]).ok_or_else(foreign), "{moved}");
    Ok(())
}

// --- [PUBLICATION]

#[rstest]
#[case::ipv4("A", &["192.0.2.1", "198.51.100.7"], 0)]
#[case::ipv6("AAAA", &["2001:db8::1", "2001:db8::2"], 1)]
#[case::alias("CNAME", &["my_host.xn--bcher-kva.example."], 86_400)]
fn proxying_keeps_the_values_and_refuses_an_explicit_ttl(#[case] kind: &str, #[case] values: &[&str], #[case] seconds: u32) -> Result<(), Failure> {
    let explicit = Ttl::Seconds(seconds);
    let direct = RecordSet::parse(OWNER, kind, explicit, values.iter().copied())?;
    let automatic = published(&direct.clone().with_ttl(Ttl::Automatic)?, Ttl::Automatic, false)?;
    assert_eq!(automatic.with_ttl(explicit)?, direct, "{kind} restoring {explicit:?}");
    let proxy = published(&direct.clone().proxied()?, Ttl::Automatic, true)?;
    assert_eq!((proxy.key(), proxy.values()), (direct.key(), direct.values()), "{kind} after proxying");
    assert_eq!(proxy.clone().with_ttl(Ttl::Automatic)?, proxy, "{kind} keeping its automatic TTL");
    assert_matches!(proxy.with_ttl(explicit), Err(DnsError::Refused { subject, .. }) if subject == format!("{OWNER} {kind}"), "{explicit:?} on proxied {kind}");
    Ok(())
}

#[rstest]
#[case::text("TXT", r#""a" "bc""#)]
#[case::mail("MX", "10 mx.example.")]
#[case::pointer("PTR", "host.example.")]
#[case::nameserver("NS", "ns.example.")]
#[case::service("SRV", "5 37 5060 chat.example.")]
#[case::issuer("CAA", r#"0 issue "ca.example""#)]
#[case::binding("SVCB", "7 svc.example. port=8443")]
#[case::https("HTTPS", "1 . port=8443")]
fn other_record_types_refuse_proxying(#[case] kind: &str, #[case] value: &str) -> Result<(), Failure> {
    let direct = RecordSet::parse(OWNER, kind, Ttl::Automatic, [value])?;
    assert_matches!(direct.proxied(), Err(DnsError::Refused { subject, .. }) if subject == format!("{OWNER} {kind}"), "{kind} {value}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::empty(RecordType::A, json!([]))]
#[case::address_families(RecordType::A, json!([{"A":"192.0.2.1"}, {"AAAA":"2001:db8::1"}]))]
#[case::text_beside_address(RecordType::TXT, json!([{"TXT":{"txt_data":[[65]]}}, {"A":"192.0.2.1"}]))]
#[case::two_aliases(RecordType::CNAME, json!([{"CNAME":"origin.example."}, {"CNAME":"edge.example."}]))]
#[case::same_name_octets(RecordType::NS, json!([{"NS":"edge.example."}, {"PTR":"edge.example."}]))]
#[case::same_address_and_text_octets(RecordType::A, json!([{"A":"3.97.98.99"}, {"TXT":{"txt_data":[[97,98,99]]}}]))]
#[case::update(RecordType::A, json!([{"Update0":"A"}]))]
#[case::opaque_address(RecordType::A, json!([{"Unknown":{"code":"A","rdata":{"anything":[192,0,2,1]}}}]))]
#[case::opaque_duplicate(RecordType::A, json!([{"A":"192.0.2.1"},{"Unknown":{"code":"A","rdata":{"anything":[192,0,2,1]}}}]))]
#[case::missing_text(RecordType::TXT, json!([{"TXT":{"txt_data":[]}}]))]
#[case::unsupported(RecordType::NULL, json!([{"NULL":{"anything":[8]}}]))]
fn every_member_must_supply_data_of_one_supported_type(#[case] kind: RecordType, #[case] values: Value) -> Result<(), Failure> {
    let data = Vec::<RData>::deserialize(&values)?;
    let subjects = data.iter().map(|value| format!("{OWNER} {}", value.record_type())).collect::<BTreeSet<_>>();
    assert_matches!(RecordSet::new(Name::from_ascii(OWNER)?, TTL, data), Err(DnsError::Refused { subject, .. }) if subjects.contains(&subject) || subjects.is_empty() && subject == OWNER, "{kind} {values}");
    Ok(())
}

#[rstest]
#[case::one_character_string(0, 255)]
#[case::maximum_rdata(255, 254)]
fn one_more_octet_exceeds_a_txt_limit(#[case] full: usize, #[case] last: usize) -> Result<(), Failure> {
    let chunks = |size| [vec!["y".repeat(255); full], vec!["z".repeat(size)]].concat();
    let text = |size| chunks(size).iter().map(|chunk| format!("\"{chunk}\"")).join(" ");
    let valid = document(RecordType::TXT, TTL, false, &[&text(last)]);
    let set = RecordSet::deserialize(&valid)?;
    assert_eq!(serde_json::to_value(&set)?, valid, "{full} full strings and {last} octets");
    let octets = chunks(last + 1).into_iter().map(String::into_bytes).collect_vec();
    let data = Vec::<RData>::deserialize(json!([{"TXT": {"txt_data": octets}}]))?;
    let wire = document(RecordType::TXT, TTL, false, &[&text(last + 1)]);
    assert_matches!(RecordSet::deserialize(&wire), Err(error) if error.is_data(), "{full} full strings and one octet past {last}");
    assert_matches!(RecordSet::new(Name::from_ascii(OWNER)?, TTL, data), Err(DnsError::Protocol { source, .. }) if source.is::<ParseError>(), "{full} full strings and one octet past {last}");
    Ok(())
}

#[rstest]
#[case::wrong_family(RecordType::A, "192.0.2.1", RecordType::AAAA)]
#[case::alias_as_address(RecordType::CNAME, "edge.example.", RecordType::A)]
#[case::ipv6_as_ipv4(RecordType::AAAA, "2001:db8::1", RecordType::A)]
fn a_stored_key_must_agree_with_its_values(#[case] kind: RecordType, #[case] data: &str, #[case] wrong: RecordType) -> Result<(), Failure> {
    let valid = document(kind, TTL, false, &[data]);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&valid)?)?, valid, "{kind} {data}");
    let invalid = document(wrong, TTL, false, &[data]);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}

#[rstest]
#[case::ipv4(RecordType::A, "192.0.2.1", 0)]
#[case::ipv6(RecordType::AAAA, "2001:db8::1", 1)]
#[case::alias(RecordType::CNAME, "edge.example.", 300)]
fn stored_proxying_requires_an_automatic_ttl(#[case] kind: RecordType, #[case] data: &str, #[case] seconds: u32) -> Result<(), Failure> {
    let explicit = Ttl::Seconds(seconds);
    let direct = document(kind, explicit, false, &[data]);
    let proxy = document(kind, Ttl::Automatic, true, &[data]);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&direct)?)?, direct, "{kind} {seconds}");
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&proxy)?)?, proxy, "{kind} automatic");
    let invalid = document(kind, explicit, true, &[data]);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}

#[test]
fn automatic_ttl_does_not_make_stored_text_proxyable() -> Result<(), Failure> {
    let direct = document(RecordType::TXT, Ttl::Automatic, false, &[r#""A""#]);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&direct)?)?, direct, "direct text");
    let invalid = document(RecordType::TXT, Ttl::Automatic, true, &[r#""A""#]);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}
