use core::{iter::empty, net::IpAddr, ops::Range};
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::{CNAME, MX, NS, NULL, PTR, SRV, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::{Strategy, any};
use proptest::sample::{Index, select, subsequence};
use proptest::{option, prop_assert_eq, prop_oneof, property_test};
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::Observation;
use zirbana_dns::name_servers::{Absence, Answer};
use zirbana_dns::propagation::Expectation;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, zones::Zone};

// --- [FIXTURES] ------------------------------------------------------------------------

const RECORD_NAME: &str = "www.example.com.";
const TTL: Ttl = Ttl::Seconds(120);

const PARAMETERS: [(&str, [&str; 2]); 5] =
    [("alpn", ["h2", "h3"]), ("port", ["8443", "443"]), ("ipv4hint", ["192.0.2.1", "192.0.2.2"]), ("ipv6hint", ["2001:db8::1", "2001:db8::2"]), ("key667", ["hello", "world"])];

const TARGETED: [fn(Name) -> RData; 5] = [
    |target| RData::CNAME(CNAME(target)),
    |target| RData::NS(NS(target)),
    |target| RData::PTR(PTR(target)),
    |target| RData::MX(MX::new(10, target)),
    |target| RData::SRV(SRV::new(5, 60, 5_060, target)),
];
const TEXTS: [(RecordType, &str); 9] = [
    (RecordType::CAA, r#"0 issue "ca.example; \"a\"""#),
    (RecordType::CAA, r#"128 iodef "mailto:team@example.net""#),
    (RecordType::HTTPS, "1 . alpn=h2,h3 no-default-alpn port=8443"),
    (RecordType::NAPTR, r#"100 50 "s" "http+N2L+N2C+N2R" "" www.example.com."#),
    (RecordType::SSHFP, "4 2 123456789ABCDEF67890123456789ABCDEF67890123456789ABCDEF678901234"),
    (RecordType::SVCB, "16 svc.example.net. mandatory=port,alpn alpn=h2 port=8443"),
    (RecordType::SVCB, "7 svc.example.net. ipv4hint=192.0.2.1,192.0.2.2 ech=AAECAw== ipv6hint=2001:db8::1"),
    (RecordType::SVCB, "1 svc.example.net. key667=hello"),
    (RecordType::TLSA, "3 1 1 D2ABDE240D7CD3EE6B4B28C54DF034B97983A1D16E8A410E4561CB106618E971"),
];

fn names(labels: Range<usize>) -> impl Strategy<Value = Name> {
    vec(vec(any::<u8>(), 1..64), labels).prop_filter_map("a name", |labels| Name::from_labels(labels.into_iter().chain([b"example".to_vec(), b"com".to_vec()])).ok())
}

fn values() -> impl Strategy<Value = RData> {
    prop_oneof![
        any::<IpAddr>().prop_map(RData::from),
        select(&TEXTS[..]).prop_filter_map("a value in text", |(kind, text)| RData::try_from_str(kind, text).ok()),
        vec(vec(any::<u8>(), 0..6), 1..4).prop_filter_map("a text", |strings| TXT::try_new(strings.into_iter()).ok().map(RData::TXT)),
        (select(&TARGETED[..]), names(0..3)).prop_map(|(record, target)| record(target)),
    ]
}

fn direct(kind: &str, texts: &[&str]) -> Result<RecordSet, DnsError> { RecordSet::parse(RECORD_NAME, kind, TTL, texts.iter().copied()) }

fn proxied(kind: &str, text: &str) -> Result<RecordSet, DnsError> { RecordSet::parse(RECORD_NAME, kind, Ttl::Automatic, [text])?.proxied() }

fn served(ttl: u32, set: Result<RecordSet, DnsError>) -> Result<Answer, DnsError> { set.map(|set| Answer::Served { ttl, values: set.values().clone() }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECORD_SETS]

#[property_test]
fn a_decimal_escape_is_its_octet_in_names_and_text(#[strategy = vec(vec(any::<u8>(), 1..64), 1..4)] labels: Vec<Vec<u8>>, #[strategy = vec(vec(any::<u8>(), 0..6), 1..4)] strings: Vec<Vec<u8>>) {
    let escaped = |octets: &Vec<u8>| octets.iter().map(|octet| format!("\\{octet:03}")).join("");
    let name = labels.iter().map(escaped).join(".");
    let text = strings.iter().map(|string| format!("\"{}\"", escaped(string))).join(" ");
    let set = RecordSet::new(Name::from_labels(labels)?, TTL, [RData::TXT(TXT::try_new(strings.into_iter())?)])?;
    prop_assert_eq!(RecordSet::parse(&name, "TXT", TTL, [text.as_str()])?, set);
}

#[property_test]
fn a_set_comes_back_from_storage_as_itself(#[strategy = names(1..3)] name: Name, #[strategy = values()] value: RData) {
    let set = RecordSet::new(name, TTL, [value])?;
    prop_assert_eq!(RecordSet::deserialize(json!(set))?, set);
}

#[test]
fn a_ds_record_is_the_octets_of_its_text() -> Result<(), DnsError> {
    let set = direct("DS", &["60485 5 1 2BB183AF5F22588179A53B0A 98631FAD1A292118"])?;
    let octets = [0xEC, 0x45, 5, 1, 0x2B, 0xB1, 0x83, 0xAF, 0x5F, 0x22, 0x58, 0x81, 0x79, 0xA5, 0x3B, 0x0A, 0x98, 0x63, 0x1F, 0xAD, 0x1A, 0x29, 0x21, 0x18];
    assert_eq!(set.values().iter().collect_vec(), [&RData::Unknown { code: RecordType::DS, rdata: NULL::with(octets.to_vec()) }], "as RFC 4034 encodes its example");
    assert_eq!(set.zone_values().collect_vec(), ["60485 5 1 2BB183AF5F22588179A53B0A98631FAD1A292118"]);
    Ok(())
}

#[property_test]
fn service_bindings_are_one_value_exactly_when_every_parameter_agrees(
    #[strategy = select(vec!["HTTPS", "SVCB"])] kind: &'static str,
    #[strategy = subsequence(&PARAMETERS[..], 1..=5).prop_shuffle()] parameters: Vec<(&'static str, [&'static str; 2])>,
    #[strategy = option::of(any::<Index>())] changed: Option<Index>,
) {
    let changed = changed.map(|index| index.index(parameters.len()));
    let first = parameters.iter().map(|(key, [value, _])| format!("{key}={value}")).join(" ");
    let second = parameters.iter().enumerate().rev().map(|(at, (key, [value, other]))| format!("{key}={}", if changed == Some(at) { other } else { value })).join(" ");
    let texts = [format!("1 . {first}"), format!("1 . {second}")];
    let set = RecordSet::parse(RECORD_NAME, kind, TTL, texts.iter().map(String::as_str))?;
    let peer = texts.iter().map(|text| RData::try_from_str(set.key().kind, text)).collect::<Result<Vec<_>, _>>()?;
    prop_assert_eq!(&RecordSet::new(set.key().name.clone(), TTL, peer)?, &set, "as another reader finds {:?}", texts);
    prop_assert_eq!(set.values().len(), 1 + usize::from(changed.is_some()), "{:?}", texts);
}

#[rstest]
#[case::escaped_dot(r"us\.East.Bücher.example", r"us\.east.xn--bcher-kva.example.")]
#[case::wildcard("*._acme-Challenge.XN--Bcher-kva.example.", "*._acme-challenge.xn--bcher-kva.example.")]
#[case::underscore_beside_unicode("K1_a._domainkey.bücher.example", "k1_a._domainkey.xn--bcher-kva.example.")]
fn a_name_is_held_absolute_in_lower_case_ascii(#[case] written: &str, #[case] held: &str) -> Result<(), DnsError> {
    assert_eq!(RecordSet::parse(written, "TXT", TTL, ["proof"])?.key().name.to_ascii(), held);
    Ok(())
}

#[rstest]
#[case::no_value(|| RecordSet::parse(RECORD_NAME, "A", TTL, []), RECORD_NAME)]
#[case::two_aliases(|| RecordSet::parse(RECORD_NAME, "CNAME", TTL, ["a.example.", "b.example."]), "www.example.com. CNAME")]
#[case::two_types(|| RecordSet::new(Name::root(), TTL, [RData::from(IpAddr::from([192, 0, 2, 1])), RData::from(IpAddr::from([0_u16; 8]))]), ". A")]
#[case::text_without_a_string(|| RecordSet::new(Name::root(), TTL, TXT::try_new(empty::<Vec<u8>>()).map(RData::TXT)), ". TXT")]
#[case::ttl_of_a_proxied_set(|| RecordSet::parse(RECORD_NAME, "A", TTL, ["192.0.2.1"])?.proxied()?.with_ttl(TTL), "www.example.com. A")]
#[case::proxied_text(|| RecordSet::parse(RECORD_NAME, "TXT", TTL, ["a"])?.proxied(), "www.example.com. TXT")]
fn a_set_no_zone_can_serve_is_refused(#[case] set: fn() -> Result<RecordSet, DnsError>, #[case] want: &str) {
    let refused = set();
    assert!(matches!(&refused, Err(DnsError::Refused { subject, .. }) if subject == want), "{refused:?} names {want}");
}

// --- [ANSWERS]

#[rstest]
#[case::exactly_its_values(|| Ok((Expectation::Published(direct("A", &["192.0.2.1"])?), served(120, direct("A", &["192.0.2.1"]))?)), true)]
#[case::one_value_more(|| Ok((Expectation::Published(direct("A", &["192.0.2.1"])?), served(120, direct("A", &["192.0.2.1", "192.0.2.2"]))?)), false)]
#[case::another_lifetime(|| Ok((Expectation::Published(direct("A", &["192.0.2.1"])?), served(300, direct("A", &["192.0.2.1"]))?)), false)]
#[case::lifetime_of_a_delegation(|| Ok((Expectation::Published(direct("NS", &["ns.example.net."])?), served(300, direct("NS", &["ns.example.net."]))?)), true)]
#[case::addresses_of_the_proxy(|| Ok((Expectation::Published(proxied("A", "192.0.2.1")?), served(300, direct("A", &["104.16.0.1"]))?)), true)]
#[case::origin_beside_the_proxy(|| Ok((Expectation::Published(proxied("A", "192.0.2.1")?), served(300, direct("A", &["104.16.0.1", "192.0.2.1"]))?)), false)]
#[case::proof_beside_other_text(|| Ok((Expectation::Included(direct("TXT", &["proof"])?), served(3_600, direct("TXT", &["other", "proof"]))?)), true)]
#[case::one_of_two_proofs(|| Ok((Expectation::Included(direct("TXT", &["first", "second"])?), served(120, direct("TXT", &["first"]))?)), false)]
#[case::proof_gone_beside_other_text(|| Ok((Expectation::Withdrawn(direct("TXT", &["proof"])?), served(120, direct("TXT", &["other"]))?)), true)]
#[case::address_left(|| Ok((Expectation::Withdrawn(direct("A", &["192.0.2.1", "192.0.2.2"])?), served(120, direct("A", &["192.0.2.2"]))?)), false)]
#[case::proxy_still_answers(|| Ok((Expectation::Withdrawn(proxied("A", "192.0.2.1")?), served(300, direct("A", &["104.16.0.1"]))?)), false)]
#[case::name_gone(|| Ok((Expectation::Withdrawn(direct("A", &["192.0.2.1"])?), Answer::Absent(Absence::Name))), true)]
#[case::name_unknown_yet(|| Ok((Expectation::Published(direct("A", &["192.0.2.1"])?), Answer::Absent(Absence::Name))), false)]
#[case::silence(|| Ok((Expectation::Withdrawn(direct("A", &["192.0.2.1"])?), Answer::Silent("timeout".to_owned()))), false)]
fn an_answer_proves_what_was_published_or_withdrawn(#[case] seen: fn() -> Result<(Expectation, Answer), DnsError>, #[case] is_proven: bool) -> Result<(), DnsError> {
    let (expected, answer) = seen()?;
    assert_eq!(expected.holds(&answer), is_proven, "{} {expected}, and a server answers {answer}", expected.key());
    Ok(())
}

#[rstest]
#[case::another_address(|| Ok((vec![direct("A", &["192.0.2.1"])?], vec![direct("A", &["192.0.2.2"])?], vec![Expectation::Published(direct("A", &["192.0.2.2"])?)])))]
#[case::alias_to_address(|| Ok((vec![direct("CNAME", &["shop.example.net."])?], vec![direct("A", &["192.0.2.1"])?], vec![Expectation::Published(direct("A", &["192.0.2.1"])?)])))]
#[case::address_behind_the_proxy(|| {
    let (address, alias) = (direct("A", &["192.0.2.1"])?, proxied("CNAME", "shop.example.net.")?);
    Ok((vec![address.clone()], vec![alias.clone()], vec![Expectation::Published(alias), Expectation::Withdrawn(address)]))
})]
#[case::proxied_alias_to_ipv4(|| {
    let (alias, address) = (proxied("CNAME", "shop.example.net.")?, direct("A", &["192.0.2.1"])?);
    Ok((vec![alias], vec![address.clone()], vec![Expectation::Published(address), Expectation::Absent(direct("AAAA", &["2001:db8::1"])?.key().clone())]))
})]
#[case::proxied_alias_to_ipv6(|| {
    let (alias, address) = (proxied("CNAME", "shop.example.net.")?, direct("AAAA", &["2001:db8::1"])?);
    Ok((vec![alias], vec![address.clone()], vec![Expectation::Published(address), Expectation::Absent(direct("A", &["192.0.2.1"])?.key().clone())]))
})]
#[case::proxied_families_to_ipv4(|| {
    let (left, address) = (proxied("AAAA", "2001:db8::1")?, direct("A", &["192.0.2.1"])?);
    Ok((vec![proxied("A", "192.0.2.1")?, left.clone()], vec![address.clone()], vec![Expectation::Published(address), Expectation::Absent(left.key().clone())]))
})]
#[case::out_of_the_proxy_and_gone(|| Ok((vec![proxied("CNAME", "shop.example.net.")?], Vec::new(), vec![Expectation::Withdrawn(proxied("CNAME", "shop.example.net.")?)])))]
fn a_publication_expects_the_answers_that_retire_its_former_ones(#[case] change: fn() -> Result<(Vec<RecordSet>, Vec<RecordSet>, Vec<Expectation>), DnsError>) -> Result<(), DnsError> {
    let (former, desired, expected) = change()?;
    let zone = Zone { domain: "example.com".to_owned(), provider: None, account: None, status: None, visibility: None, name_servers: BTreeSet::new() };
    assert_eq!(Publication::new(Observation::new("held", "held", None, true, zone), Uuid::nil(), former).revised(desired).expectations(), expected);
    Ok(())
}
