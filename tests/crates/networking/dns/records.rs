use core::assert_matches;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeSet;

use async_trait::async_trait;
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
use zirbana_accounts::Operation;
use zirbana_dns::DnsError;
use zirbana_dns::changes::{Capabilities, ObservedRecord, RecordChange, RecordPlan};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneProvider, Zones};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "www.example.com.";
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
struct Authority(RecordSet);

#[async_trait]
impl ZoneProvider for Authority {
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        let zone = Zone { domain: domain.to_owned(), provider: None, id: domain.to_owned(), account: None, status: None, visibility: None, name_servers: BTreeSet::new() };
        Ok(Some((zone, None)))
    }

    async fn records(&self, _: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        Ok(keys.get(self.0.key()).into_iter().map(|key| ObservedRecord { key: key.clone(), value: Some(self.0.clone()), owner: None, native: Value::Null }).collect())
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<(Zone, Option<Operation>), DnsError> { Err(DnsError::Refused { subject: domain.to_owned(), reason: "read-only zone" }) }

    async fn change(&self, zone: &Zone, _: &[RecordChange], _: &[ObservedRecord], _: &str) -> Result<Vec<Operation>, DnsError> {
        Err(DnsError::Refused { subject: zone.domain.clone(), reason: "read-only zone" })
    }
}

fn reload<T: Serialize + DeserializeOwned>(value: &T) -> serde_json::Result<T> { T::deserialize(serde_json::to_value(value)?) }

#[track_caller]
fn published(set: &RecordSet, ttl: Ttl, proxied: bool) -> serde_json::Result<RecordSet> {
    let stored = reload(set)?;
    assert_eq!((&stored, set.ttl(), set.is_proxied()), (set, ttl, proxied), "publication of {set:?}");
    Ok(stored)
}

fn document(kind: RecordType, ttl: Ttl, proxied: bool, values: &Value) -> Value { json!({"key": {"name": OWNER, "kind": kind}, "ttl": ttl, "proxied": proxied, "values": values}) }

fn binding(name: Name) -> SVCB { SVCB::new(7, name, vec![(SvcParamKey::Port, SvcParamValue::Port(8443))]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONSTRUCTION]

#[rstest]
#[case::empty(&[], &[])]
#[case::ipv4(&[WEST, EAST, WEST], &[(RecordType::A, [EAST, WEST].as_slice())])]
#[case::mapped_ipv4_is_ipv6(&[MAPPED], &[(RecordType::AAAA, [MAPPED].as_slice())])]
#[case::both_families(&[WEST, IPV6, EAST, MAPPED, WEST, IPV6], &[(RecordType::A, [EAST, WEST].as_slice()), (RecordType::AAAA, &[MAPPED, IPV6])])]
fn address_order_and_repetition_do_not_change_the_published_families(#[case] addresses: &[IpAddr], #[case] families: &[(RecordType, &[IpAddr])]) -> Result<(), Failure> {
    let family = |set: RecordSet| {
        let stored = published(&set, TTL, false)?;
        let ips = stored.values().iter().map(|data| data.ip_addr().ok_or_else(|| Failure::Address(Box::new(data.clone())))).collect::<Result<Vec<_>, _>>()?;
        Ok((stored.key().name.to_ascii(), stored.key().kind, ips.into_iter().sorted().collect_vec()))
    };
    let publication = |order| RecordSet::addresses("WWW.Example.COM", TTL, order)?.into_iter().map(family).collect::<Result<Vec<_>, Failure>>().map(|sets| sets.into_iter().sorted().collect_vec());
    let got = addresses.iter().copied().permutations(addresses.len()).unique().map(publication).collect::<Result<BTreeSet<_>, _>>()?;
    let expected = families.iter().map(|&(kind, ips)| (OWNER.to_owned(), kind, ips.to_vec())).collect_vec();
    assert_eq!(got, BTreeSet::from([expected]), "all orders of {addresses:?}");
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
fn every_presentation_order_gives_the_same_dns_octets(#[case] kind: &str, #[case] inputs: &[&str], #[case] expected: &[&[u8]]) -> Result<(), Failure> {
    let publication = |order| {
        let set = RecordSet::parse("WWW.Example.COM", kind, TTL, order)?;
        let stored = published(&set, TTL, false)?;
        let bytes = stored.values().iter().map(BinEncodable::to_bytes).collect::<Result<Vec<_>, _>>()?;
        Ok((stored.key().name.to_ascii(), stored.key().kind.to_string(), bytes.into_iter().sorted().collect_vec()))
    };
    let got = inputs.iter().copied().permutations(inputs.len()).unique().map(publication).collect::<Result<BTreeSet<_>, Failure>>()?;
    let want = (OWNER.to_owned(), kind.to_owned(), expected.iter().copied().map(<[u8]>::to_vec).collect_vec());
    assert_eq!(got, BTreeSet::from([want]), "{kind} {inputs:?}");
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
#[case::selector("k1_a._domainkey.xn--bcher-kva.example", "edge.example.net.")]
#[case::destination("www.example.com", "my_host.xn--bcher-kva.example.")]
#[case::both("k1_a._domainkey.xn--bcher-kva.example", "mx_.xn--maana-pta.example.")]
fn saved_alias_keeps_both_dns_names(#[case] owner: &str, #[case] target: &str) -> Result<(), Failure> {
    let alias = RecordSet::parse(owner, "CNAME", TTL, [target])?.proxied()?;
    let stored = published(&alias, Ttl::Automatic, true)?;
    assert_eq!(stored.key().name.to_ascii(), format!("{owner}."), "{owner}");
    assert_matches!(stored.values().iter().exactly_one(), Ok(RData::CNAME(CNAME(name))) if name.to_ascii() == target, "{target}");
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
        let key = json!({"name": name, "kind": "CNAME"});
        let previous = json!({"key": key, "ttl": {"Seconds": 91}, "proxied": false, "values": [{"CNAME": "old.example.net."}]});
        let desired = json!({"key": key, "ttl": "Automatic", "proxied": true, "values": [{"CNAME": destination}]});
        json!({
            "zone": {"domain": "xn--bcher-kva.example", "id": "zone-4", "nameServers": [], "visibility": "public", "provider": null, "account": "acct", "status": null},
            "owner": "mail", "conditional": true, "keys": [key],
            "expected": [{"key": key, "value": previous, "owner": "mail", "native": {"name": "k1_a.bücher.example.", "CNAME": "raw.bücher.example."}}],
            "changes": [{"Update": {"previous": previous, "desired": desired}}]
        })
    };
    let loaded = RecordPlan::deserialize(plan(owner, target))?;
    let stored = reload(&loaded)?;
    assert_eq!(stored.changes(), loaded.changes(), "{owner} -> {target}");
    assert_eq!(serde_json::to_value(stored)?, plan(ascii_owner, ascii_target), "{owner} -> {target}");
    Ok(())
}

#[tokio::test]
async fn a_saved_challenge_adds_its_proof_beside_existing_txt_chunks_at_the_held_ttl() -> Result<(), Failure> {
    let name = "_acme-challenge.store_eu.xn--bcher-kva.example.";
    let previous = RecordSet::parse(name, "TXT", Ttl::Seconds(91), [r#""a" "bc""#])?;
    let proof = RecordSet::parse(name, "TXT", TTL, ["abc"])?;
    let zone = Zones::from(Authority(previous.clone())).open("xn--bcher-kva.example").await?;
    let saved = reload(&zone.present_challenge("shop", &proof, false).await?)?;
    let desired = RecordSet::parse(name, "TXT", Ttl::Seconds(91), [r#""a" "bc""#, "abc"])?;
    assert_eq!(saved.changes(), [RecordChange::Update { previous, desired }], "{name}");
    Ok(())
}

// --- [PUBLICATION]

#[rstest]
#[case::ipv4("A", &["192.0.2.1", "198.51.100.7"])]
#[case::ipv6("AAAA", &["2001:db8::1", "2001:db8::2"])]
#[case::alias("CNAME", &["my_host.xn--bcher-kva.example."])]
fn only_direct_publication_allows_explicit_ttl_changes(
    #[case] kind: &str,
    #[case] values: &[&str],
    #[values(Ttl::Automatic, TTL)] start: Ttl,
    #[values(0, 1, 60, 86_400)] seconds: u32,
) -> Result<(), Failure> {
    let initial = RecordSet::parse(OWNER, kind, start, values.iter().copied())?;
    let direct = published(&initial, start, false)?;
    let explicit = Ttl::Seconds(seconds);
    let updated = published(&direct.clone().with_ttl(explicit)?, explicit, false)?;
    let automatic = published(&updated.clone().with_ttl(Ttl::Automatic)?, Ttl::Automatic, false)?;
    assert_eq!(automatic.clone().with_ttl(start)?, initial, "{kind} restoring {start:?} after {explicit:?}");
    let proxy = published(&direct.proxied()?, Ttl::Automatic, true)?;
    assert_eq!((proxy.key(), proxy.values()), (initial.key(), initial.values()), "{kind} after proxying");
    let repeated = [updated.proxied()?, automatic.proxied()?, proxy.clone().proxied()?, proxy.clone().with_ttl(Ttl::Automatic)?];
    assert_eq!(repeated.each_ref(), [&proxy; 4], "{kind} after {explicit:?}");
    match proxy.clone().with_ttl(explicit) {
        Err(DnsError::Refused { subject, .. }) => assert_eq!(subject, format!("{OWNER} {kind}"), "{explicit:?} on {proxy:?}"),
        outcome => assert_eq!(published(&outcome?, Ttl::Automatic, true)?, proxy, "{explicit:?} on {kind}"),
    }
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
fn unproxyable_records_accept_ttl_changes_alone(#[case] kind: &str, #[case] value: &str, #[values(Ttl::Automatic, TTL)] start: Ttl) -> Result<(), Failure> {
    let initial = RecordSet::parse(OWNER, kind, start, [value])?;
    let direct = published(&initial, start, false)?;
    assert_matches!(direct.clone().proxied(), Err(DnsError::Refused { subject, .. }) if subject == format!("{OWNER} {kind}"), "{direct:?}");
    let updated = published(&direct.with_ttl(Ttl::Seconds(1))?, Ttl::Seconds(1), false)?;
    let automatic = published(&updated.with_ttl(Ttl::Automatic)?, Ttl::Automatic, false)?;
    assert_eq!(automatic.with_ttl(start)?, initial, "restoring {start:?} on {kind} {value}");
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
    let wire = document(kind, TTL, false, &values);
    assert_matches!(RecordSet::new(Name::from_ascii(OWNER)?, TTL, data), Err(DnsError::Refused { subject, .. }) if subjects.contains(&subject) || subjects.is_empty() && subject == OWNER, "{wire}");
    assert_matches!(RecordSet::deserialize(&wire), Err(error) if error.is_data(), "{wire}");
    Ok(())
}

#[rstest]
#[case::one_character_string(0, 255)]
#[case::maximum_rdata(255, 254)]
fn one_more_octet_exceeds_a_txt_limit(#[case] full: usize, #[case] last: usize) -> Result<(), Failure> {
    let text = |size| {
        let chunks = [vec![vec![b'y'; 255]; full], vec![vec![b'z'; size]]].concat();
        json!([{"TXT": {"txt_data": chunks}}])
    };
    let valid = document(RecordType::TXT, TTL, false, &text(last));
    let set = RecordSet::deserialize(&valid)?;
    assert_eq!(serde_json::to_value(&set)?, valid, "{full} full strings and {last} octets");
    let invalid = text(last + 1);
    let data = Vec::<RData>::deserialize(&invalid)?;
    let wire = document(RecordType::TXT, TTL, false, &invalid);
    assert_matches!(RecordSet::deserialize(&wire), Err(error) if error.is_data(), "{full} full strings and one octet past {last}");
    assert_matches!(RecordSet::new(Name::from_ascii(OWNER)?, TTL, data), Err(DnsError::Protocol { source, .. }) if source.is::<ParseError>(), "{full} full strings and one octet past {last}");
    Ok(())
}

#[rstest]
#[case::wrong_family(RecordType::A, json!([{"A":"192.0.2.1"}]), RecordType::AAAA)]
#[case::address_as_alias(RecordType::A, json!([{"A":"192.0.2.1"}]), RecordType::CNAME)]
#[case::ipv6_as_ipv4(RecordType::AAAA, json!([{"AAAA":"2001:db8::1"}]), RecordType::A)]
fn a_stored_key_must_agree_with_its_values(#[case] kind: RecordType, #[case] data: Value, #[case] wrong: RecordType) -> Result<(), Failure> {
    let valid = document(kind, TTL, false, &data);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&valid)?)?, valid, "{kind} {data}");
    let invalid = document(wrong, TTL, false, &data);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}

#[rstest]
#[case::ipv4(RecordType::A, json!([{"A":"192.0.2.1"}]))]
#[case::ipv6(RecordType::AAAA, json!([{"AAAA":"2001:db8::1"}]))]
#[case::alias(RecordType::CNAME, json!([{"CNAME":"edge.example."}]))]
fn stored_proxying_requires_an_automatic_ttl(#[case] kind: RecordType, #[case] data: Value, #[values(0, 1, 300)] seconds: u32) -> Result<(), Failure> {
    let explicit = Ttl::Seconds(seconds);
    let direct = document(kind, explicit, false, &data);
    let proxy = document(kind, Ttl::Automatic, true, &data);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&direct)?)?, direct, "{kind} {seconds}");
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&proxy)?)?, proxy, "{kind} automatic");
    let invalid = document(kind, explicit, true, &data);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}

#[test]
fn automatic_ttl_does_not_make_stored_text_proxyable() -> Result<(), Failure> {
    let text = json!([{"TXT":{"txt_data":[[65]]}}]);
    let direct = document(RecordType::TXT, Ttl::Automatic, false, &text);
    assert_eq!(serde_json::to_value(RecordSet::deserialize(&direct)?)?, direct, "direct text");
    let invalid = document(RecordType::TXT, Ttl::Automatic, true, &text);
    assert_matches!(RecordSet::deserialize(&invalid), Err(error) if error.is_data(), "{invalid}");
    Ok(())
}
