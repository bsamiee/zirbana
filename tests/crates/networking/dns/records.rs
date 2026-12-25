use core::error::Error;
use core::iter::repeat;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use hickory_resolver::proto::rr::rdata::TXT;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::BinEncodable;
use itertools::Itertools;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::{option, prop_assert, prop_assert_eq, prop_oneof, property_test};
use rstest::rstest;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Provider, ProviderError, Scope, Supplier};
use zirbana_dns::{DnsError, Publication};
use zirbana_dns::changes::{Capabilities, Record, RecordChange, RecordPlan};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneClient, ZoneProvider};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "www.example.com.";
const CHALLENGE: &str = "_acme-challenge.example.com.";
const SHOP: Uuid = Uuid::from_u128(4);
const STRANGER: Uuid = Uuid::from_u128(5);
const TTL: Ttl = Ttl::Seconds(120);
const NAMES: &[(&str, &str)] = &[
    (r"us\.East.Bücher.example", r"us\.east.xn--bcher-kva.example."),
    ("*._acme-Challenge.XN--Bcher-kva.example.", "*._acme-challenge.xn--bcher-kva.example."),
    ("K1_a._domainkey.example", "k1_a._domainkey.example."),
];

// --- [TYPES] ---------------------------------------------------------------------------

type Rows = BTreeMap<RecordSet, Option<Uuid>>;

#[derive(Debug)]
struct Authority {
    capabilities: Capabilities,
    written: Vec<bool>,
    rows: Mutex<Rows>,
}

impl Authority {
    fn held(&self) -> MutexGuard<'_, Rows> { self.rows.lock().unwrap_or_else(PoisonError::into_inner) }
}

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
    fn capabilities(&self) -> Capabilities { self.capabilities }

    fn serving<'zones>(&'zones self, name: &'zones str) -> Discovery<'zones, Zone> {
        let zone = Zone { domain: name.to_owned(), provider: None, account: None, status: None, visibility: None, name_servers: BTreeSet::new() };
        stream::iter([Ok(Observation::new(name, name, None, true, zone))]).boxed()
    }

    async fn records(&self, _: &Observation<Zone>, _: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let observe = |(set, mark): (RecordSet, Option<Uuid>)| Observation { owner: mark.map(Owner::Request), ..Record::observe(set.key().clone(), None, Some(Ok(set)), Value::Null) };
        Ok(self.held().clone().into_iter().map(observe).collect())
    }

    async fn change(&self, _: &Observation<Zone>, changes: &[RecordChange], claimed: &[Observation<Record>], owner: Uuid) -> Result<Vec<Operation>, DnsError> {
        let mut held = self.held().clone();
        let (mut written, mut writes) = (self.written.iter().copied().chain(repeat(true)), Vec::new());
        for change in changes {
            let wanted = rows(self.capabilities, change.desired(), Some(owner))?;
            let found = claimed.iter().filter_map(|row| row.observed.value.clone()).filter(|row| row.key() == change.key()).collect::<BTreeSet<_>>();
            let whole = self.capabilities.conditional.then(|| written.next()).flatten();
            writes.extend(found.symmetric_difference(&wanted.keys().cloned().collect()).filter(|_| whole.or_else(|| written.next()) == Some(true)).map(|row| (row.clone(), wanted.get(row).copied())));
        }
        for (row, mark) in writes.into_iter().sorted_by_key(|(_, mark)| mark.is_some()) {
            match mark {
                Some(mark) if !held.keys().any(|other| is_beside(other.key(), row.key())) => held.insert(row, mark),
                Some(_) => None,
                None => held.remove(&row),
            };
        }
        *self.held() = held;
        Ok(Vec::new())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn broken(source: impl Into<Box<dyn Error + Send + Sync>>) -> DnsError { DnsError::Protocol { operation: "prepare the case".into(), source: source.into() } }

fn decoded<T: DeserializeOwned>(document: Value) -> Result<T, DnsError> { T::deserialize(document).map_err(broken) }

fn typed(values: Value) -> Result<RecordSet, DnsError> { RecordSet::new(Name::from_ascii(OWNER).map_err(broken)?, TTL, decoded::<Vec<RData>>(values)?) }

fn rows<'set>(capabilities: Capabilities, sets: impl IntoIterator<Item = &'set RecordSet>, mark: Option<Uuid>) -> Result<Rows, DnsError> {
    let split = |set: &RecordSet| {
        let single = |value: &RData| RecordSet::new(set.key().name.clone(), set.ttl(), [value.clone()]);
        if capabilities.conditional { vec![Ok(set.clone())] } else { set.values().iter().map(single).collect() }
    };
    sets.into_iter().flat_map(split).map_ok(|row| (row, mark.filter(|_| capabilities.marks_records))).collect()
}

fn is_beside(held: &RecordKey, key: &RecordKey) -> bool { held.name == key.name && [held.kind, key.kind].contains(&RecordType::CNAME) }

fn values(rows: Rows) -> Vec<RecordSet> { rows.into_keys().collect() }

fn left(capabilities: Capabilities, before: &Rows, written: &[bool], plan: impl AsyncFnOnce(&ZoneClient) -> Result<RecordPlan, DnsError>) -> Result<Rows, DnsError> {
    let authority = Arc::new(Authority { capabilities, written: written.to_vec(), rows: Mutex::new(before.clone()) });
    Builder::new_current_thread().build().map_err(broken)?.block_on(async {
        let zone = ZoneClient::open(Arc::<Authority>::clone(&authority), "example.com", None).await?;
        zone.apply(&decoded::<RecordPlan>(json!(plan(&zone).await?))?).await
    })?;
    Ok(authority.held().clone())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn providers() -> impl Strategy<Value = Capabilities> {
    let each = Capabilities::default();
    select(vec![each, Capabilities { conditional: true, ..each }, Capabilities { proxies: true, marks_records: true, ..each }])
}

fn set(name: &'static str, kind: &'static str, values: &'static [&'static str], most: usize) -> impl Strategy<Value = RecordSet> {
    (subsequence(values, 1..=most), select(vec![300, 600])).prop_filter_map("a record set", move |(values, seconds)| RecordSet::parse(name, kind, Ttl::Seconds(seconds), values).ok())
}

fn contents(empty: u32) -> impl Strategy<Value = Vec<RecordSet>> {
    let at = |name| {
        let alias = set(name, "CNAME", &["a.example.net", "b.example.net"], 1).prop_map(|alias| vec![alias]);
        let others = (option::of(set(name, "A", &["192.0.2.1", "192.0.2.2", "192.0.2.3"], 3)), option::of(set(name, "TXT", &["one", "two"], 2)));
        prop_oneof![empty => Just(Vec::new()), 1 => alias, 2 => others.prop_map(|(addresses, text)| addresses.into_iter().chain(text).collect::<Vec<_>>())]
    };
    (at(OWNER), at("*.example.com")).prop_map(|sets| <[_; 2]>::from(sets).concat())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [VALUES]

#[rstest]
#[case::ipv4(RecordType::A, "192.0.2.1", "192.0.2.1")]
#[case::ipv6(RecordType::AAAA, "2001:DB8:0:0:0:0:0:1", "2001:db8::1")]
#[case::issuer(RecordType::CAA, r#"128 ISSUE "Ca.example; \"a\"""#, r#"128 issue "Ca.example; \"a\"""#)]
#[case::alias(RecordType::CNAME, "@", "@")]
#[case::name_server(RecordType::NS, "@", "@")]
#[case::pointer(RecordType::PTR, "@", "@")]
#[case::mail(RecordType::MX, "10 @", "10 @")]
#[case::service(RecordType::SRV, "5 37  5060 @", "5 37 5060 @")]
#[case::text(RecordType::TXT, r#"Plain "a b""#, r#""Plain" "a b""#)]
#[case::binding_at_its_owner(RecordType::HTTPS, "1 . alpn=h2,h3 port=8443", "1 . alpn=h2,h3 port=8443")]
#[case::binding_with_hints(RecordType::SVCB, "7 @ ipv4hint=192.0.2.1,192.0.2.2 ech=AAECAw== ipv6hint=2001:db8::1", "7 @ ipv4hint=192.0.2.1,192.0.2.2 ech=AAECAw== ipv6hint=2001:db8::1")]
#[case::binding_in_any_order(RecordType::SVCB, "16 @ alpn=h2 mandatory=ipv4hint,alpn ipv4hint=192.0.2.1", "16 @ mandatory=alpn,ipv4hint alpn=h2 ipv4hint=192.0.2.1")]
#[case::binding_with_an_unregistered_key(RecordType::SVCB, "1 @ key667=hello", "1 @ key667=hello")]
#[case::binding_with_a_key_alone(RecordType::HTTPS, "1 @ alpn=h2 no-default-alpn", "1 @ alpn=h2 no-default-alpn")]
fn a_set_is_read_and_stored_as_the_distinct_octets_of_its_values(#[case] kind: RecordType, #[case] loose: &str, #[case] exact: &str) -> Result<(), Box<dyn Error>> {
    let targets = NAMES.iter().take(match kind {
        RecordType::CNAME => 1,
        RecordType::HTTPS | RecordType::SVCB => 3,
        _ => 2,
    });
    let (loose, exact): (Vec<_>, Vec<_>) = targets.map(|(written, stored)| (loose.replace('@', written.trim_start_matches("*.")), exact.replace('@', stored.trim_start_matches("*.")))).unzip();
    let peer = |texts: &[String]| texts.iter().map(|text| RData::try_from_str(kind, text)).collect::<Result<Vec<_>, _>>();
    let octets = peer(&exact)?.iter().map(BinEncodable::to_bytes).collect::<Result<BTreeSet<_>, _>>()?.into_iter().collect::<Vec<_>>();
    for (written, name) in NAMES {
        let read = RecordSet::parse(written, &kind.to_string(), TTL, loose.iter().map(String::as_str))?;
        assert_eq!(RecordSet::new(Name::from_str_relaxed(written)?, TTL, [peer(&loose)?, peer(&exact)?].concat())?, read, "typed values of {written} in both spellings");
        let proxy = read.clone().proxied().ok();
        let is_proxied = [RecordType::A, RecordType::AAAA, RecordType::CNAME].contains(&kind);
        assert_eq!(proxy.as_ref().map(|set| (set.ttl(), set.is_proxied())), is_proxied.then_some((Ttl::Automatic, true)), "proxied {written}");
        for set in [Some(read), proxy].into_iter().flatten() {
            let (stored, key) = (decoded::<RecordSet>(json!(set))?, decoded::<RecordKey>(json!(set.key()))?);
            let sent = stored.values().iter().map(BinEncodable::to_bytes).collect::<Result<Vec<_>, _>>()?;
            assert_eq!((stored.key().to_string(), &sent), (format!("{name} {kind}"), &octets), "octets of {written}");
            assert_eq!((&stored, &key), (&set, set.key()), "{written} from storage");
        }
    }
    Ok(())
}

#[property_test]
fn text_keeps_every_octet_and_the_bounds_of_its_strings(#[strategy = vec(vec(any::<u8>(), 0..6), 1..4)] strings: Vec<Vec<u8>>) {
    let text = strings.iter().map(|octets| format!("\"{}\"", octets.iter().map(|octet| format!("\\{octet:03}")).join(""))).join(" ");
    let set = RecordSet::new(Name::from_ascii(OWNER)?, Ttl::Automatic, [RData::TXT(TXT::try_new(strings.into_iter())?)])?;
    prop_assert_eq!(&RecordSet::parse(OWNER, "TXT", Ttl::Automatic, [text.as_str()])?, &set);
    prop_assert_eq!(decoded::<RecordSet>(json!(set))?, set);
}

#[test]
fn a_unicode_name_keeps_an_underscore_inside_a_label() -> Result<(), DnsError> {
    let set = RecordSet::parse("k1_a._domainkey.bücher.example", "TXT", TTL, ["proof"])?;
    assert_eq!(set.key().to_string(), "k1_a._domainkey.xn--bcher-kva.example. TXT", "a DKIM selector on an IDN domain");
    Ok(())
}

#[test]
fn addresses_make_one_set_of_each_family() -> Result<(), Box<dyn Error>> {
    let addresses = ["198.51.100.7", "::ffff:192.0.2.1", "192.0.2.1", "198.51.100.7"].map(str::parse::<IpAddr>).into_iter().collect::<Result<Vec<_>, _>>()?;
    let want = [RecordSet::parse(OWNER, "A", TTL, ["192.0.2.1", "198.51.100.7"])?, RecordSet::parse(OWNER, "AAAA", TTL, ["::ffff:192.0.2.1"])?];
    assert_eq!(RecordSet::addresses(OWNER, TTL, addresses)?.into_iter().collect::<BTreeSet<_>>(), BTreeSet::from(want), "a mapped address stays IPv6");
    Ok(())
}

#[rstest]
#[case::no_value(|| RecordSet::parse(OWNER, "A", TTL, []), Some(OWNER))]
#[case::address_of_the_other_family(|| RecordSet::parse(OWNER, "A", TTL, ["2001:db8::1"]), None)]
#[case::two_aliases(|| RecordSet::parse(OWNER, "CNAME", TTL, ["a.example.", "b.example."]), Some("www.example.com. CNAME"))]
#[case::two_types_of_the_same_octets(|| typed(json!([{"A": "3.97.98.99"}, {"TXT": {"txt_data": [[97, 98, 99]]}}])), Some("www.example.com. A"))]
#[case::opaque_twin(|| typed(json!([{"A": "192.0.2.1"}, {"Unknown": {"code": "A", "rdata": {"anything": [192, 0, 2, 1]}}}])), Some("www.example.com. A"))]
#[case::text_without_a_string(|| typed(json!([{"TXT": {"txt_data": []}}])), Some("www.example.com. TXT"))]
#[case::string_past_255_octets(|| typed(json!([{"TXT": {"txt_data": [vec![97; 256]]}}])), None)]
#[case::ttl_of_a_proxied_set(|| RecordSet::parse(OWNER, "A", TTL, ["192.0.2.1"])?.proxied()?.with_ttl(TTL), Some("www.example.com. A"))]
#[case::stored_ttl_of_a_proxied_set(|| decoded::<RecordSet>(json!({"name": OWNER, "type": "A", "ttl": 300, "proxied": true, "values": ["192.0.2.1"]})), None)]
#[case::stored_proxied_text(|| decoded::<RecordSet>(json!({"name": OWNER, "type": "TXT", "proxied": true, "values": ["a"]})), None)]
fn a_set_no_zone_can_serve_is_refused(#[case] set: fn() -> Result<RecordSet, DnsError>, #[case] want: Option<&str>) {
    let subject = set().map_err(|error| if let DnsError::Refused { subject, .. } = error { Some(subject) } else { None });
    assert_eq!(subject, Err(want.map(str::to_owned)), "the refused name or key, none where the text or document cannot be read");
}

// --- [CHANGES]

#[property_test]
fn a_plan_replaces_our_sets_alone_or_refuses_a_key_another_holds(
    #[strategy = providers()] capabilities: Capabilities,
    #[strategy = contents(1)] previous: Vec<RecordSet>,
    #[strategy = contents(1)] desired: Vec<RecordSet>,
    #[strategy = contents(9)] others: Vec<RecordSet>,
    #[strategy = weighted(0.25)] is_twin: bool,
    is_marked: bool,
    #[strategy = vec(any::<bool>(), 12)] written: Vec<bool>,
) {
    let strangers = if is_twin { &previous } else { &others };
    let mark = (is_marked && capabilities.marks_records).then_some(STRANGER);
    let foreign = strangers.iter().filter(|set| mark.is_some() || !previous.contains(set)).collect::<Vec<_>>();
    let ours = previous.iter().filter(|set| strangers.iter().all(|held| held.key() != set.key()));
    let before = rows(capabilities, strangers, mark)?.into_iter().chain(rows(capabilities, ours, Some(SHOP))?).collect::<Rows>();
    let is_wanted = |key: &RecordKey| desired.iter().any(|set| set.key() == key);
    let is_taken = |&key: &&RecordKey| foreign.iter().any(|held| held.key() == key || is_wanted(key) && is_beside(held.key(), key));
    let taken = previous.iter().chain(&desired).map(RecordSet::key).filter(is_taken).map(ToString::to_string).collect::<BTreeSet<_>>();

    let publication = |zone: &ZoneClient| Publication { previous: previous.clone(), ..Publication::new(zone.zone().clone(), SHOP, desired.clone()) };
    match left(capabilities, &before, &[], async |zone| zone.plan(&publication(zone), false).await) {
        Err(DnsError::Refused { subject, .. }) => prop_assert!(taken.iter().any(|key| subject.starts_with(key)), "{subject} is refused, others hold {taken:?}"),
        whole => {
            prop_assert_eq!(taken, BTreeSet::new());
            let want = values(rows(capabilities, foreign.into_iter().chain(&desired), None)?);
            prop_assert_eq!(&values(whole?), &want);
            let cut = left(capabilities, &before, &written, async |zone| zone.plan(&publication(zone), false).await)?;
            let resumed = left(capabilities, &cut, &[], async |zone| zone.plan(&publication(zone), true).await)?;
            prop_assert_eq!(values(resumed), want, "taken up from {:?}", cut);
        }
    }
}

#[property_test]
fn a_challenge_adds_its_proof_beside_held_text_and_removes_nothing_else(
    #[strategy = providers()] capabilities: Capabilities,
    #[strategy = option::of(set(CHALLENGE, "TXT", &[r#""a" "bc""#, "other"], 2))] held: Option<RecordSet>,
) {
    let proof = RecordSet::parse(CHALLENGE, "TXT", TTL, ["abc"])?;
    let both = held.iter().chain([&proof]).flat_map(|set| set.values().clone());
    let both = RecordSet::new(proof.key().name.clone(), held.as_ref().map_or(TTL, RecordSet::ttl), both)?;
    let before = rows(capabilities, &held, Some(STRANGER))?;
    let present = left(capabilities, &before, &[], async |zone| zone.present_challenge(SHOP, &proof, false).await)?;
    prop_assert_eq!(values(present.clone()), values(rows(capabilities, [&both], None)?));
    prop_assert_eq!(&left(capabilities, &present, &[], async |zone| zone.present_challenge(SHOP, &proof, true).await)?, &present);
    prop_assert_eq!(left(capabilities, &present, &[], async |zone| zone.clean_up_challenge(SHOP, &proof).await)?, before);
}
