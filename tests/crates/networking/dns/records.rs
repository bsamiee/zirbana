use core::{assert_matches, net::IpAddr, ops::Range};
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
use zirbana_dns::DnsError;
use zirbana_dns::records::{RecordSet, Ttl};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_NAME: &str = "www.example.com.";
const TTL: Ttl = Ttl::Seconds(120);

const PARAMETERS: [(&str, [&str; 2]); 5] =
    [("alpn", ["h2", "h3"]), ("port", ["8443", "443"]), ("ipv4hint", ["192.0.2.1", "192.0.2.2"]), ("ipv6hint", ["2001:db8::1", "2001:db8::2"]), ("key667", ["hello", "world"])];

// --- [FIXTURES] ------------------------------------------------------------------------

fn names(labels: Range<usize>) -> impl Strategy<Value = Name> {
    vec(vec(any::<u8>(), 1..64), labels).prop_filter_map("a name", |labels| Name::from_labels(labels.into_iter().chain([b"example".to_vec(), b"com".to_vec()])).ok())
}

fn values() -> impl Strategy<Value = RData> {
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
    prop_oneof![
        any::<IpAddr>().prop_map(RData::from),
        select(&TEXTS[..]).prop_filter_map("a value in text", |(kind, text)| RData::try_from_str(kind, text).ok()),
        vec(vec(any::<u8>(), 0..6), 1..4).prop_filter_map("a text", |strings| TXT::try_new(strings.into_iter()).ok().map(RData::TXT)),
        (select(&TARGETED[..]), names(0..3)).prop_map(|(record, target)| record(target)),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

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
    let set = RecordSet::parse(RECORD_NAME, "DS", TTL, ["60485 5 1 2BB183AF5F22588179A53B0A 98631FAD1A292118"])?;
    let octets = vec![0xEC, 0x45, 5, 1, 0x2B, 0xB1, 0x83, 0xAF, 0x5F, 0x22, 0x58, 0x81, 0x79, 0xA5, 0x3B, 0x0A, 0x98, 0x63, 0x1F, 0xAD, 0x1A, 0x29, 0x21, 0x18];
    assert_eq!(set.values(), &BTreeSet::from([RData::Unknown { code: RecordType::DS, rdata: NULL::with(octets) }]), "as RFC 4034 encodes its example");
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

#[test]
fn a_name_with_two_aliases_is_refused_before_a_supplier_keeps_one_of_them() {
    let refused = RecordSet::parse(RECORD_NAME, "CNAME", TTL, ["a.example.", "b.example."]);
    assert_matches!(refused, Err(DnsError::Refused { subject, .. }) if subject == "www.example.com. CNAME");
}
