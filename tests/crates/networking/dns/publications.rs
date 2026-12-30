use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, slice::from_ref, time::Duration};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use jiff::Timestamp;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::{option, prop_assert, prop_assert_eq, prop_oneof, property_test};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, Capacity, Quota, RequestLimits, TtlLimits};
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::records::{RecordChange, RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{ApexTtls, Content, Record, Visibility, Zone, ZoneClient, ZoneProvider};
use zirbana_dns::{DnsError, Publication, Stage};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const DOMAIN: &str = "example.com";
pub(crate) const HOST: &str = "www.example.com";
pub(crate) const SHOP: Uuid = Uuid::from_u128(4);
pub(crate) const STRANGER: Uuid = Uuid::from_u128(5);
pub(crate) const WITHIN: Duration = Duration::from_secs(30);

const TYPES: &[RecordType] = &[RecordType::A, RecordType::AAAA, RecordType::CNAME, RecordType::NS, RecordType::TXT];

pub(crate) const OURS: [&[&str]; 3] = [&["shop.example.net.", "example.com."], &["192.0.2.1", "192.0.2.2"], &["one"]];
pub(crate) const THEIRS: [&[&str]; 3] = [&["team.example.net."], &["198.51.100.1", "192.0.2.1"], &["other"]];

#[derive(Debug, Clone)]
pub(crate) enum Fault {
    Rejection,
    LostRequest,
    LostReply,
    HalfWritten,
    TornSet,
    Overtaken(RecordSet),
}

#[derive(Debug, Clone)]
struct Row {
    id: usize,
    owner: Option<Uuid>,
    set: RecordSet,
}

#[derive(Debug)]
pub(crate) struct InMemoryProvider {
    zone: Zone,
    capabilities: Capabilities,
    rows: Mutex<Vec<Row>>,
    aliases: Mutex<BTreeSet<RecordKey>>,
    faults: Mutex<VecDeque<Fault>>,
    is_deleted: AtomicBool,
}

impl InMemoryProvider {
    pub(crate) fn new(domain: &str, visibility: Visibility, name_servers: &[&str], capabilities: Capabilities) -> Arc<Self> {
        let name_servers = name_servers.iter().map(|&server| server.to_owned()).collect();
        let zone = Zone { domain: domain.to_owned(), provider: Some(Provider::Google), account: None, status: None, visibility: Some(visibility), name_servers };
        let ttl = TtlLimits { minimum: capabilities.ttl.minimum.max(5), lowest: 1, maximum: None, automatic: capabilities.proxies };
        let capabilities = Capabilities { types: TYPES, ttl, ..capabilities };
        Arc::new(Self { zone, capabilities, rows: Mutex::default(), aliases: Mutex::default(), faults: Mutex::default(), is_deleted: AtomicBool::default() })
    }

    fn private(separate_records: bool, marks_records: bool) -> Arc<Self> {
        Self::new(DOMAIN, Visibility::Private, &[], Capabilities { marked_types: marked_types(marks_records), proxies: true, separate_records, ..Capabilities::default() })
    }

    pub(crate) async fn client(self: &Arc<Self>) -> Result<ZoneClient, DnsError> { ZoneClient::open(Arc::<Self>::clone(self), &self.zone.domain, Some("zone")).await }

    pub(crate) fn put(&self, owner: impl Into<Option<Uuid>>, set: &RecordSet) -> Result<(), DnsError> {
        let mut rows = self.rows.lock();
        let owner = owner.into().filter(|_| self.capabilities.marked_types.contains(&set.key().kind));
        let id = rows.iter().map(|row| row.id + 1).max().unwrap_or_default();
        if !self.capabilities.separate_records {
            rows.retain(|row| row.set.key() != set.key());
            rows.push(Row { id, owner, set: set.clone() });
            return Ok(());
        }
        let missing = set.values().iter().filter(|value| !rows.iter().any(|row| row.set.key() == set.key() && row.set.values().contains(value)));
        let single = |value: &RData| RecordSet::new(set.key().name.clone(), Ttl::Automatic, [value.clone()]).and_then(|row| if set.is_proxied() { row.proxied() } else { row.with_ttl(set.ttl()) });
        let added = missing.map(single).collect::<Result<Vec<_>, _>>()?;
        rows.extend(added.into_iter().enumerate().map(|(offset, set)| Row { id: id + offset, owner, set }));
        Ok(())
    }

    pub(crate) fn replace(&self, sets: &[RecordSet]) -> Result<(), DnsError> {
        self.rows.lock().clear();
        sets.iter().try_for_each(|set| self.put(None::<Uuid>, set))
    }

    pub(crate) fn fail(&self, fault: Fault) { self.faults.lock().push_back(fault); }

    pub(crate) fn contents(&self) -> BTreeSet<(RecordKey, Ttl, RData)> { values(self.rows.lock().iter().map(|row| &row.set)) }
}

#[cfg(target_os = "linux")]
impl InMemoryProvider {
    pub(crate) fn set_aliases(&self, keys: impl IntoIterator<Item = RecordKey>) { *self.aliases.lock() = keys.into_iter().collect(); }

    pub(crate) fn set_deleted(&self, is_deleted: bool) { self.is_deleted.store(is_deleted, Ordering::Relaxed); }

    pub(crate) fn zone_file(&self) -> String {
        let lines = |set: &RecordSet| {
            let (name, kind, ttl) = (set.key().name.to_ascii(), set.key().kind, set.ttl().lifetime().as_secs());
            set.zone_values().map(|value| format!("{name} {ttl} {kind} {value}")).collect::<Vec<_>>()
        };
        self.rows.lock().iter().flat_map(|row| lines(&row.set)).collect::<Vec<_>>().join("\n")
    }
}

#[async_trait]
impl Scope for InMemoryProvider {
    fn provider(&self) -> Provider { Provider::Google }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }
}

#[async_trait]
impl Supplier<Zone> for InMemoryProvider {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { self.capabilities }

    fn list(&self) -> Discovery<'_, Zone> {
        let zone = (!self.is_deleted.load(Ordering::Relaxed)).then(|| Ok(Observation::new("zone", "zone", None, true, self.zone.clone())));
        stream::iter(zone).boxed()
    }
}

#[async_trait]
impl ZoneProvider for InMemoryProvider {
    fn serving<'zones>(&'zones self, _: &'zones Name) -> Discovery<'zones, Zone> { self.list() }

    async fn capacity(&self, _: &Observation<Zone>) -> Result<Capacity, DnsError> {
        Ok(Capacity { capabilities: self.capabilities, quota: Quota::default(), request: RequestLimits::default(), protected: BTreeSet::new(), is_signed: false })
    }

    async fn records(&self, _: &Observation<Zone>, _: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let observe = |Row { id, owner, set }: &Row| {
            let record = Record { key: set.key().clone(), content: Content::Set(set.clone()), native: Value::Null };
            Observation::new(id.to_string(), id.to_string(), owner.map(Owner::Request), true, record)
        };
        let alias = |key: &RecordKey| {
            let record = Record { key: key.clone(), content: Content::Alias { target: "balancer.example.net.".to_owned() }, native: Value::Null };
            Observation::new(key.to_string(), key.to_string(), None, true, record)
        };
        Ok(self.rows.lock().iter().map(observe).chain(self.aliases.lock().iter().map(alias)).collect())
    }

    async fn change(&self, _: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], owner: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let rejection = || DnsError::from(Provider::Google.refuse(DOMAIN, Refusal::State("the change does not fit the zone")));
        let silence = || DnsError::from(ProviderError::TimedOut.unconfirmed());
        let fault = self.faults.lock().pop_front();
        if let Some(Fault::Overtaken(set)) = &fault {
            self.put(STRANGER, set)?;
        }
        let replaced = previous.iter().map(|row| row.identity.id.clone()).collect::<BTreeSet<_>>();
        let at_keys = self.rows.lock().iter().filter(|row| changes.iter().any(|change| change.key == *row.set.key())).map(|row| row.id.to_string()).collect::<BTreeSet<_>>();
        let is_exact = if self.capabilities.separate_records { replaced.is_subset(&at_keys) } else { replaced == at_keys };
        let torn = |change: &RecordChange| {
            let part = change.desired.iter().find_map(|set| set.values().first().map(|value| RecordSet::new(set.key().name.clone(), set.ttl(), [value.clone()])));
            Ok::<_, DnsError>(RecordChange { desired: part.transpose()?, ..change.clone() })
        };
        let (written, answer) = match fault {
            Some(Fault::Rejection) => return Err(rejection()),
            _ if !is_exact => return Err(rejection()),
            Some(Fault::LostRequest) => return Err(silence()),
            Some(Fault::LostReply) => (changes.to_vec(), Err(silence())),
            Some(Fault::HalfWritten) => (changes.iter().take(1).cloned().collect(), Err(silence())),
            Some(Fault::TornSet) => (changes.iter().take(1).map(torn).collect::<Result<_, _>>()?, Err(silence())),
            Some(Fault::Overtaken(_)) | None => (changes.to_vec(), Ok(Vec::new())),
        };
        self.rows.lock().retain(|row| !(replaced.contains(&row.id.to_string()) && written.iter().any(|change| change.key == *row.set.key())));
        written.iter().filter_map(|change| change.desired.as_ref()).try_for_each(|set| self.put(owner, set))?;
        answer
    }

    async fn apex_ttls(&self, _: &Observation<Zone>) -> Result<ApexTtls, DnsError> { Ok(ApexTtls { name_servers: 300, start_of_authority: None }) }

    async fn set_apex_ttls(&self, _: &Observation<Zone>, _: ApexTtls) -> Result<Vec<Operation>, DnsError> { Ok(Vec::new()) }
}

pub(crate) const fn marked_types(marks_records: bool) -> &'static [RecordType] { if marks_records { TYPES } else { &[] } }

pub(crate) fn values<'set>(sets: impl IntoIterator<Item = &'set RecordSet>) -> BTreeSet<(RecordKey, Ttl, RData)> {
    sets.into_iter().flat_map(|set| set.values().iter().map(|value| (set.key().clone(), set.ttl(), value.clone()))).collect()
}

pub(crate) fn record(name: &str, kind: &str, seconds: u32, texts: &[&str]) -> Result<RecordSet, DnsError> { RecordSet::parse(name, kind, Ttl::Seconds(seconds), texts.iter().copied()) }

async fn publish(zone: &ZoneClient, publication: Publication) -> Outcome<(Publication, Result<Publication, DnsError>)> {
    let mut stored = json!(publication);
    let outcome = zone.publish(publication, WITHIN, async |stage: &Publication| {
        stored = json!(stage);
        Ok(())
    });
    let outcome = outcome.await;
    Ok((Publication::deserialize(stored)?, outcome))
}

pub(crate) fn record_sets([aliases, addresses, texts]: [&'static [&'static str]; 3]) -> impl Strategy<Value = Vec<RecordSet>> {
    let at = |name: &'static str| {
        let set = |kind: &'static str, texts: &'static [&'static str], most: usize| {
            (subsequence(texts, 1..=most), select(vec![300, 600])).prop_filter_map("a record set", move |(chosen, seconds)| record(name, kind, seconds, &chosen).ok())
        };
        let others = (option::of(set("A", addresses, addresses.len())), option::of(set("TXT", texts, texts.len())));
        prop_oneof![
            2 => Just(Vec::new()),
            1 => set("CNAME", aliases, 1).prop_map(|alias| vec![alias]),
            2 => others.prop_map(|(address, text)| address.into_iter().chain(text).collect::<Vec<_>>()),
        ]
    };
    (at(HOST), at("*.example.com")).prop_map(|sets| <[_; 2]>::from(sets).concat())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTINUATION]

#[rstest]
#[case::rejected(Fault::Rejection, |stage: &Stage| matches!(stage, Stage::Unsent { .. }))]
#[case::request_lost(Fault::LostRequest, |stage: &Stage| matches!(stage, Stage::Sent { .. }))]
#[case::half_written(Fault::HalfWritten, |stage: &Stage| matches!(stage, Stage::Sent { .. }))]
#[case::reply_lost(Fault::LostReply, |stage: &Stage| *stage == Stage::Served)]
#[tokio::test]
async fn the_next_call_finishes_a_failed_publication(
    #[case] fault: Fault,
    #[case] is_expected: fn(&Stage) -> bool,
    #[values(false, true)] separate_records: bool,
    #[values(false, true)] marks_records: bool,
) -> Outcome {
    let provider = InMemoryProvider::private(separate_records, marks_records);
    let zone = provider.client().await?;
    let others = [record(HOST, "TXT", 300, &["theirs"])?, record("mail.example.com", "A", 300, &["198.51.100.1"])?];
    others.iter().try_for_each(|set| provider.put(STRANGER, set))?;
    let former = record(HOST, "A", 300, &["192.0.2.1"])?;
    let desired = [record(HOST, "A", 300, &["192.0.2.2"])?, record("api.example.com", "A", 300, &["192.0.2.2"])?];
    let (first, served) = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([former.clone()])).await?;
    assert_eq!(served?, first, "the last stored value is the one the call returns");
    provider.fail(fault);
    let (stored, outcome) = publish(&zone, first.revised(desired.clone())).await?;
    assert!(is_expected(&stored.stage), "{outcome:?} left {:?}", stored.stage);
    assert_eq!(outcome.is_err_and(|error| error.is_rejected()), matches!(stored.stage, Stage::Unsent { .. }), "a rejection alone says that nothing was written");
    let finished = publish(&zone, stored).await?.1?;
    assert_eq!(provider.contents(), values(others.iter().chain(&desired)));
    assert_eq!(finished.former_answers().map(|cached| &cached.records).collect::<Vec<_>>(), [&former], "resolvers can still hold the address that was replaced");
    Ok(())
}

#[rstest]
#[case::another_address(&["192.0.2.3"])]
#[case::nothing(&[])]
#[tokio::test]
async fn other_records_replace_those_of_an_unfinished_publication(
    #[case] addresses: &[&str],
    #[values(Fault::LostRequest, Fault::HalfWritten)] fault: Fault,
    #[values(false, true)] separate_records: bool,
) -> Outcome {
    let provider = InMemoryProvider::private(separate_records, false);
    let zone = provider.client().await?;
    let [former, unfinished] = ["192.0.2.1", "192.0.2.2"].map(|address| ["api.example.com", HOST].map(|name| record(name, "A", 300, &[address])));
    let (former, unfinished) = (former.into_iter().collect::<Result<Vec<_>, _>>()?, unfinished.into_iter().collect::<Result<Vec<_>, _>>()?);
    let first = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised(former)).await?.1?;
    provider.fail(fault);
    let (stored, _) = publish(&zone, first.revised(unfinished)).await?;
    let desired = if addresses.is_empty() { Vec::new() } else { vec![record(HOST, "A", 300, addresses)?] };
    publish(&zone, stored.revised(desired.clone())).await?.1?;
    assert_eq!(provider.contents(), values(&desired), "nothing of the earlier two publications is left");
    Ok(())
}

#[rstest]
#[case::after_a_rejection(Fault::Rejection, false, true)]
#[case::after_a_lost_request(Fault::LostRequest, false, false)]
#[case::marked_by_its_owner(Fault::LostRequest, true, true)]
#[tokio::test]
async fn an_equal_record_is_ours_if_a_request_may_have_written_it(#[case] fault: Fault, #[case] marks_records: bool, #[case] is_foreign: bool) -> Outcome {
    let provider = InMemoryProvider::private(false, marks_records);
    let zone = provider.client().await?;
    let desired = record(HOST, "A", 300, &["192.0.2.1"])?;
    provider.fail(fault);
    let (stored, _) = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([desired.clone()])).await?;
    provider.put(STRANGER, &desired)?;
    let refusal = publish(&zone, stored).await?.1.err();
    assert_eq!(matches!(&refusal, Some(DnsError::Refused { subject, .. }) if *subject == desired.key().to_string()), is_foreign, "{refusal:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_unmarked_record_equal_to_one_whose_request_was_lost_stays(#[values(false, true)] separate_records: bool) -> Outcome {
    let provider = InMemoryProvider::private(separate_records, true);
    let zone = provider.client().await?;
    let [lost, next] = ["192.0.2.1", "192.0.2.2"].try_map(|address| record(HOST, "A", 300, &[address]))?;
    provider.fail(Fault::LostRequest);
    let (stored, _) = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([lost.clone()])).await?;
    provider.put(None::<Uuid>, &lost)?;
    let refusal = publish(&zone, stored.revised([next])).await?.1;
    assert_matches!(refusal, Err(DnsError::Refused { subject, .. }) if subject == lost.key().to_string());
    assert_eq!(provider.contents(), values(from_ref(&lost)), "our own request would have marked it");
    Ok(())
}

#[tokio::test]
async fn nothing_is_written_that_was_not_stored_before() -> Outcome {
    let provider = InMemoryProvider::private(false, false);
    let zone = provider.client().await?;
    let publication = Publication::new(zone.zone().clone(), SHOP, []).revised([record(HOST, "A", 300, &["192.0.2.1"])?]);
    let unstored = zone.publish(publication.clone(), WITHIN, async |_: &Publication| Err::<(), Box<dyn core::error::Error>>("the disk is full".into())).await;
    let late = zone.publish(publication, Duration::ZERO, async |_: &Publication| Err::<(), Box<dyn core::error::Error>>("a late publication reached its store".into())).await;
    let late = late.err().and_then(|error| error.downcast::<DnsError>().ok()).map(|error| *error);
    assert_eq!((unstored.err().map(|error| error.to_string()), provider.contents()), (Some("the disk is full".to_owned()), BTreeSet::new()));
    assert_matches!(late, Some(DnsError::Provider(ProviderError::TimedOut)));
    Ok(())
}

// --- [OTHER_OWNERS]

#[property_test]
fn records_of_others_stay_as_they_are_or_the_publication_is_refused_whole(
    #[strategy = (any::<bool>(), any::<bool>())] kind: (bool, bool),
    #[strategy = record_sets(OURS)] previous: Vec<RecordSet>,
    #[strategy = record_sets(OURS)] desired: Vec<RecordSet>,
    #[strategy = record_sets(THEIRS)] others: Vec<RecordSet>,
) {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let names = |sets: &[RecordSet]| sets.iter().map(|set| set.key().name.clone()).collect::<BTreeSet<_>>();
    let provider = InMemoryProvider::private(kind.0, kind.1);
    others.iter().try_for_each(|set| provider.put(STRANGER, set))?;
    previous.iter().try_for_each(|set| provider.put(SHOP, set))?;
    let before = provider.contents();
    let is_alone = names(&others).is_disjoint(&(&names(&previous) | &names(&desired)));
    let outcome = runtime.block_on(async {
        let zone = provider.client().await?;
        zone.publish(Publication::new(zone.zone().clone(), SHOP, previous.clone()).revised(desired.clone()), WITHIN, async |_: &Publication| Ok::<_, DnsError>(())).await
    });
    match outcome {
        Ok(_) => prop_assert_eq!(provider.contents(), &(&before - &values(&previous)) | &values(&desired), "{:?} beside {:?} became {:?}", previous, others, desired),
        Err(error) => {
            prop_assert!(!is_alone && error.is_rejected(), "{error} for {desired:?} beside {others:?}");
            prop_assert_eq!(provider.contents(), before);
        }
    }
}

#[rstest]
#[case::an_edited_record("A", "192.0.2.9", "A", "192.0.2.1", false)]
#[case::an_alias_beside_text("TXT", "theirs", "CNAME", "shop.example.net.", false)]
#[case::a_direct_address_of_the_other_family("AAAA", "2001:db8::1", "A", "192.0.2.1", true)]
#[tokio::test]
async fn a_name_that_others_hold_is_refused_by_its_key(#[case] held_kind: &str, #[case] held: &str, #[case] kind: &str, #[case] text: &str, #[case] is_proxied: bool) -> Outcome {
    let provider = InMemoryProvider::private(true, true);
    let zone = provider.client().await?;
    provider.put(STRANGER, &record(HOST, held_kind, 300, &[held])?)?;
    let before = provider.contents();
    let direct = record(HOST, kind, 300, &[text])?;
    let desired = if is_proxied { direct.proxied()? } else { direct };
    let refusal = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([desired.clone()])).await?.1;
    assert_matches!(refusal, Err(DnsError::Refused { subject, .. }) if subject.starts_with(&desired.key().to_string()));
    assert_eq!(provider.contents(), before);
    Ok(())
}

#[tokio::test]
async fn a_record_somebody_changes_before_our_write_keeps_that_change() -> Outcome {
    let provider = InMemoryProvider::private(false, false);
    let zone = provider.client().await?;
    let first = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([record(HOST, "A", 300, &["192.0.2.1"])?])).await?.1?;
    let edited = record(HOST, "A", 300, &["198.51.100.1"])?;
    provider.fail(Fault::Overtaken(edited.clone()));
    let (stored, refusal) = publish(&zone, first.revised([record(HOST, "A", 300, &["192.0.2.2"])?])).await?;
    assert_matches!(refusal, Err(DnsError::Refused { subject, .. }) if subject == edited.key().to_string());
    assert_matches!(stored.stage, Stage::Unsent { .. });
    assert_eq!(provider.contents(), values(from_ref(&edited)));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn one_of_two_publishers_leaves_a_name_to_the_other(#[values(false, true)] marks_records: bool) -> Outcome {
    let provider = InMemoryProvider::private(true, marks_records);
    let zone = provider.client().await?;
    let other = record(HOST, "A", 300, &["198.51.100.1"])?;
    provider.fail(Fault::Overtaken(other.clone()));
    let ours = publish(&zone, Publication::new(zone.zone().clone(), SHOP, []).revised([record(HOST, "A", 300, &["192.0.2.1"])?])).await?.1?;
    assert_matches!(zone.changes(&ours).await, Err(DnsError::Refused { .. }), "visitors reach the addresses of both");
    publish(&zone, ours.revised([])).await?.1?;
    assert_eq!(provider.contents(), values(from_ref(&other)));
    Ok(())
}

#[tokio::test]
async fn a_publication_of_another_zone_is_refused() -> Outcome {
    let (own, other) = (InMemoryProvider::private(false, false), InMemoryProvider::new("example.org", Visibility::Private, &[], Capabilities::default()));
    let foreign = Observation { identity: zirbana_accounts::Identity { id: "other".to_owned(), immutable: "other".to_owned() }, ..other.client().await?.zone().clone() };
    let publication = Publication::new(foreign, SHOP, []).revised([record(HOST, "A", 300, &["192.0.2.1"])?]);
    let zone = own.client().await?;
    assert_matches!(zone.changes(&publication).await, Err(DnsError::Refused { .. }));
    assert_matches!(publish(&zone, publication).await?.1, Err(DnsError::Refused { .. }));
    assert_eq!(own.contents(), BTreeSet::new());
    Ok(())
}

// --- [CHALLENGES]

#[rstest]
#[tokio::test]
async fn proofs_leave_the_text_of_others_with_its_values_and_lifetime(
    #[values(false, true)] separate_records: bool,
    #[values(&[], &["theirs"])] held: &[&str],
    #[values(false, true)] is_overtaken: bool,
) -> Outcome {
    const NAME: &str = "_acme-challenge.example.com.";
    let provider = InMemoryProvider::private(separate_records, separate_records);
    let zone = provider.client().await?;
    let texts = if is_overtaken { [held, &["neighbour"]].concat() } else { held.to_vec() };
    let others = if texts.is_empty() { Vec::new() } else { vec![record(NAME, "TXT", 3_600, &texts)?] };
    if !held.is_empty() {
        provider.put(STRANGER, &record(NAME, "TXT", 3_600, held)?)?;
    }
    if is_overtaken {
        provider.fail(Fault::Overtaken(record(NAME, "TXT", 3_600, &texts)?));
    }
    let location = ChallengeLocation { name: Name::from_ascii(NAME)?, zone: Name::from_ascii("example.com.")?, aliases: Vec::new() };
    let proven = publish(&zone, zone.challenge(SHOP, &location, ["apex", "wildcard"])?).await?.1?;
    let ttl = if separate_records || others.is_empty() { 5 } else { 3_600 };
    assert_eq!(provider.contents(), values(others.iter().chain([&record(NAME, "TXT", ttl, &["apex", "wildcard"])?])), "both proofs stand beside {texts:?}");
    publish(&zone, proven.revised([])).await?.1?;
    assert_eq!(provider.contents(), values(&others));
    Ok(())
}

// --- [CACHE_EXPIRY]

#[rstest]
#[case::lifetime_lowered(&[("A", Some(3_600), "192.0.2.1"), ("A", Some(300), "192.0.2.1")], None)]
#[case::moved_after_it_was_lowered(&[("A", Some(3_600), "192.0.2.1"), ("A", Some(300), "192.0.2.1"), ("A", Some(300), "192.0.2.2")], Some(3_660))]
#[case::shorter_than_browsers_hold(&[("A", Some(5), "192.0.2.1"), ("A", Some(5), "192.0.2.2")], Some(65))]
#[case::behind_the_proxy(&[("A", Some(600), "192.0.2.1"), ("CNAME", None, "one.example.net.")], Some(660))]
#[case::proxy_retargeted(&[("CNAME", None, "one.example.net."), ("CNAME", None, "two.example.net.")], None)]
#[case::out_of_the_proxy(&[("CNAME", None, "one.example.net."), ("A", Some(600), "192.0.2.1")], Some(360))]
#[tokio::test]
async fn a_browser_can_hold_a_former_answer_for_a_minute_beyond_its_longest_lifetime(#[case] steps: &[(&str, Option<u32>, &str)], #[case] seconds: Option<u64>) -> Outcome {
    let provider = InMemoryProvider::private(false, false);
    let zone = provider.client().await?;
    let (start, mut publication) = (Timestamp::now(), Publication::new(zone.zone().clone(), SHOP, []));
    for &(kind, ttl, text) in steps {
        let set = RecordSet::parse(HOST, kind, ttl.map_or(Ttl::Automatic, Ttl::Seconds), [text])?;
        let set = if ttl.is_some() { set } else { set.proxied()? };
        publication = publish(&zone, publication.revised([set])).await?.1?;
    }
    let span = seconds.map(Duration::from_secs).map(|lifetime| (start + lifetime)..=(Timestamp::now() + lifetime));
    let until = publication.cached_until();
    assert_eq!(until.is_some(), span.is_some(), "{until:?} for {span:?}");
    assert!(until.zip(span.clone()).is_none_or(|(until, span)| span.contains(&until)), "{until:?} lies outside {span:?}");
    Ok(())
}
