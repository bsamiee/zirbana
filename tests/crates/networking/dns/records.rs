use core::{iter::empty, net::IpAddr, time::Duration};
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::TXT;
use hickory_resolver::proto::rr::{Name, RData};
use itertools::Itertools;
use jiff::Timestamp;
use proptest::sample::{Index, select, subsequence};
use proptest::{collection::vec, prelude::any};
use proptest::{option, prop_assert_eq, property_test};
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::Observation;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, zones::Zone};

// --- [FIXTURES] ------------------------------------------------------------------------

const RECORD_NAME: &str = "www.example.com.";
const TTL: Ttl = Ttl::Seconds(120);

const PARAMETERS: [(&str, [&str; 2]); 5] =
    [("alpn", ["h2", "h3"]), ("port", ["8443", "443"]), ("ipv4hint", ["192.0.2.1", "192.0.2.2"]), ("ipv6hint", ["2001:db8::1", "2001:db8::2"]), ("key667", ["hello", "world"])];

fn after(seconds: u32) -> Timestamp { Timestamp::UNIX_EPOCH + Duration::from_secs(seconds.into()) }

fn published(desired: Vec<RecordSet>) -> Publication {
    let zone = Zone { domain: "example.com".to_owned(), provider: None, account: None, status: None, plan: None, visibility: None, name_servers: BTreeSet::new() };
    Publication::new(Observation::new("held", "held", None, true, zone), Uuid::from_u128(4), desired)
}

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

// --- [CACHE_EXPIRY]

#[property_test]
fn a_moved_address_stays_cached_as_long_as_any_ttl_it_was_served_with(#[strategy = 1_u32..200_000] first: u32, #[strategy = 1_u32..200_000] lowered: u32, #[strategy = 0_u32..200_000] waited: u32) {
    let served = |address, seconds| RecordSet::parse(RECORD_NAME, "A", Ttl::Seconds(seconds), [address]).map(|set| vec![set]);
    let publication = published(served("192.0.2.1", first)?).next(served("192.0.2.1", lowered)?).settled(after(0));
    prop_assert_eq!(publication.cached_until(), None, "resolvers hold the address that is still served");
    let moved = publication.next(served("192.0.2.2", lowered)?).settled(after(waited));
    prop_assert_eq!(moved.cached_until(), Some(after(first.max(waited + lowered))));
}

#[property_test]
fn an_answer_stays_cached_after_a_name_moves_behind_the_proxy_or_out_of_it(#[strategy = 1_u32..200_000] seconds: u32, #[strategy = 0_u32..200_000] waited: u32) {
    let direct = vec![RecordSet::parse(RECORD_NAME, "A", Ttl::Seconds(seconds), ["192.0.2.1"])?];
    let proxied = |target| RecordSet::parse(RECORD_NAME, "CNAME", Ttl::Automatic, [target])?.proxied().map(|set| vec![set]);
    let behind = published(direct.clone()).next(proxied("one.example.net")?).settled(after(0));
    prop_assert_eq!(behind.cached_until(), Some(after(seconds)), "resolvers hold the address of the origin");
    let retargeted = behind.next(proxied("two.example.net")?).settled(after(seconds + waited));
    prop_assert_eq!(retargeted.cached_until(), None, "the addresses of the proxy stay the same");
    let direct = retargeted.next(direct).settled(after(seconds + waited));
    prop_assert_eq!(direct.cached_until(), Some(after(seconds + waited + 300)), "Cloudflare serves its own addresses with a TTL of 300 seconds");
}
