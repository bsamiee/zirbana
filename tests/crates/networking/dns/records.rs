use core::assert_matches;
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::{CNAME, NULL, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::any;
use proptest::sample::{Index, select, subsequence};
use proptest::{option, prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_dns::DnsError;
use zirbana_dns::records::{RecordSet, Ttl};

use crate::publications::restored;

// --- [VALUES] --------------------------------------------------------------------------

const RECORD_NAME: &str = "www.example.com.";
const TTL: Ttl = Ttl::Seconds(120);

const PARAMETERS: [(&str, [&str; 2]); 5] =
    [("alpn", ["h2", "h3"]), ("port", ["8443", "443"]), ("ipv4hint", ["192.0.2.1", "192.0.2.2"]), ("ipv6hint", ["2001:db8::1", "2001:db8::2"]), ("key667", ["hello", "world"])];

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_decimal_escape_is_its_octet_in_names_and_text_and_in_what_is_stored(
    #[strategy = vec(vec(any::<u8>(), 1..64), 1..4)] labels: Vec<Vec<u8>>,
    #[strategy = vec(vec(any::<u8>(), 0..6), 1..4)] strings: Vec<Vec<u8>>,
) {
    let escaped = |octets: &Vec<u8>| octets.iter().map(|octet| format!("\\{octet:03}")).join("");
    let written = labels.iter().map(escaped).join(".");
    let text = strings.iter().map(|string| format!("\"{}\"", escaped(string))).join(" ");
    let name = Name::from_labels(labels)?;
    let set = RecordSet::new(name.clone(), TTL, [RData::TXT(TXT::try_new(strings.into_iter())?)])?;
    prop_assert_eq!(&RecordSet::parse(&written, "TXT", TTL, [text.as_str()])?, &set);
    for stored in [set, RecordSet::new(name.clone(), TTL, [RData::CNAME(CNAME(name))])?] {
        prop_assert_eq!(restored(&stored)?, stored);
    }
}

#[rstest]
#[case::in_their_own_order("HTTPS", "1 . port=8443 alpn=h2,h3 no-default-alpn")]
#[case::that_every_client_has_to_know("SVCB", "16 svc.example.net. mandatory=port,alpn alpn=h2 port=8443")]
#[case::with_addresses_and_a_key("SVCB", "7 svc.example.net. ipv4hint=192.0.2.1,192.0.2.2 ech=AAECAw== ipv6hint=2001:db8::1")]
fn service_parameters_come_back_from_storage_as_themselves(#[case] kind: &str, #[case] value: &str) -> Result<(), DnsError> {
    let set = RecordSet::parse(RECORD_NAME, kind, TTL, [value])?;
    assert_eq!(restored(&set)?, set);
    Ok(())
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
