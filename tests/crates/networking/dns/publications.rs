use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, iter, time::Duration};
use std::collections::BTreeSet;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, future::OptionFuture, stream};
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use jiff::Timestamp;
use proptest::prelude::{Just, Strategy, any};
use proptest::sample::{select, subsequence};
use proptest::test_runner::TestCaseError;
use proptest::{array::uniform2, collection::vec, option, prop_assert, prop_oneof, property_test};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, Capacity, RequestLimits, TtlLimits};
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::zones::{Content, Record, Visibility, Zone};
use zirbana_dns::{DnsError, Publication, Write, ZoneClient, ZoneProvider};

use crate::moves::Moving;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const HOST: &str = "www.example.com";
pub(crate) const PROOFS: &str = "_acme-challenge.example.com.";
pub(crate) const SHOP: Uuid = Uuid::from_u128(4);
pub(crate) const STRANGER: Option<Uuid> = Some(Uuid::from_u128(5));
pub(crate) const WITHIN: Duration = Duration::from_mins(1);

// --- [SUPPLIERS]

pub(crate) const SETS: Capabilities = Capabilities { transaction: Some(RequestLimits { .. }), .. };
pub(crate) const OWNED_SETS: Capabilities = Capabilities { ownership: Ownership::Writable, ..SETS };
pub(crate) const RECORDS: Capabilities = Capabilities { separate_records: true, ..SETS };
pub(crate) const OWNED_RECORDS: Capabilities = Capabilities { separate_records: true, ..OWNED_SETS };
pub(crate) const KINDS: [Capabilities; 4] = [SETS, OWNED_SETS, RECORDS, OWNED_RECORDS];

// --- [DRAWN_RECORDS]

pub(crate) const OURS: [&[&str]; 3] = [&["shop.example.net.", "example.com."], &["192.0.2.1", "192.0.2.2"], &["one"]];
pub(crate) const THEIRS: [&[&str]; 3] = [&["team.example.net."], &["198.51.100.1", "192.0.2.1"], &["other"]];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Fault {
    Rejection,
    LostRequest,
    LostReply,
    HalfWritten,
    TornSet,
    Overtaken(RecordSet),
}

impl Fault {
    pub(crate) fn drawn() -> impl Strategy<Value = Option<Self>> { option::of(select(vec![Self::Rejection, Self::LostRequest, Self::LostReply, Self::HalfWritten, Self::TornSet])) }
}

#[derive(Debug)]
pub(crate) struct InMemoryProvider {
    pub(crate) zone: Observation<Zone>,
    capabilities: Capabilities,
    rows: Mutex<Vec<Observation<Record>>>,
    fault: Mutex<Option<Fault>>,
    is_deleted: AtomicBool,
}

impl InMemoryProvider {
    pub(crate) fn new(capabilities: Capabilities) -> Arc<Self> { Self::for_zone("example.com", Visibility::Private, &[], capabilities) }

    pub(crate) fn for_zone(domain: &str, visibility: Visibility, name_servers: &[&str], capabilities: Capabilities) -> Arc<Self> {
        let (id, name_servers) = (Uuid::new_v4().to_string(), name_servers.iter().map(|&server| server.to_owned()).collect());
        let zone = Zone { domain: domain.to_owned(), provider: Some(Provider::Google), account: None, status: None, visibility: Some(visibility), name_servers };
        Arc::new(Self { zone: Observation::new(&id, &id, None, Condition::Ready, zone), capabilities, rows: Mutex::default(), fault: Mutex::default(), is_deleted: AtomicBool::default() })
    }

    pub(crate) fn contents(&self) -> BTreeSet<(RecordKey, Ttl, RData)> { values(self.rows.lock().iter().filter_map(|row| row.observed.content.set())) }

    pub(crate) async fn client(self: &Arc<Self>) -> Result<ZoneClient, DnsError> { ZoneClient::open(Arc::<Self>::clone(self), &self.zone.observed.domain, Some(&self.zone.identity.id)).await }

    pub(crate) fn put(&self, owner: Option<Uuid>, set: &RecordSet) -> Result<(), DnsError> {
        let Capabilities { ownership, separate_records, .. } = self.capabilities;
        let (key, mut rows) = (set.key(), self.rows.lock());
        rows.retain(|row| separate_records || row.observed.key != *key);
        let held = rows.iter().filter(|row| row.observed.key == *key).filter_map(|row| row.observed.content.set()).flat_map(RecordSet::values).cloned().collect::<BTreeSet<_>>();
        let missing = (set.values() - &held).into_iter().collect_vec();
        let owner = owner.filter(|_| ownership == Ownership::Writable);
        let parts = missing.chunks(if separate_records { 1 } else { set.values().len() }).map(|values| RecordSet::new(key.name.clone(), set.ttl(), values.to_vec()));
        let added = parts.map_ok(|part| row(owner, key, Content::Set(part))).collect::<Result<Vec<_>, _>>()?;
        rows.extend(added);
        Ok(())
    }

    pub(crate) fn replace(&self, sets: &[RecordSet]) -> Result<(), DnsError> {
        self.rows.lock().clear();
        sets.iter().try_for_each(|set| self.put(None, set))
    }

    pub(crate) fn fail(&self, fault: impl Into<Option<Fault>>) { *self.fault.lock() = fault.into(); }

    async fn publisher(self: &Arc<Self>) -> Result<Publisher, DnsError> { Ok(Publisher::new(self.client().await?, [])) }
}

#[cfg(target_os = "linux")]
impl InMemoryProvider {
    pub(crate) fn zone_file(&self) -> Option<String> {
        let lines = |set: &RecordSet| {
            let (name, kind, ttl) = (set.key().name.to_ascii(), set.key().kind, set.ttl().lifetime().as_secs());
            set.zone_values().map(|value| format!("{name} {ttl} {kind} {value}")).collect_vec()
        };
        let is_standing = !self.is_deleted.load(Ordering::Relaxed);
        is_standing.then(|| self.rows.lock().iter().filter_map(|row| row.observed.content.set()).flat_map(lines).join("\n"))
    }

    pub(crate) fn put_alias(&self, key: &str) -> Result<(), DnsError> {
        let alias = row(None, &key.parse()?, Content::Alias { target: "balancer.example.net.".to_owned() });
        self.rows.lock().push(alias);
        Ok(())
    }

    pub(crate) fn set_deleted(&self, is_deleted: bool) { self.is_deleted.store(is_deleted, Ordering::Relaxed); }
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

    fn list(&self) -> Discovery<'_, Zone> { stream::iter((!self.is_deleted.load(Ordering::Relaxed)).then(|| Ok(self.zone.clone()))).boxed() }
}

#[async_trait]
impl ZoneProvider for InMemoryProvider {
    async fn capacity(&self, _: &Observation<Zone>) -> Result<Capacity, DnsError> { Ok(Capacity { capabilities: self.capabilities, .. }) }

    async fn records(&self, _: &Observation<Zone>, _: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> { Ok(self.rows.lock().clone()) }

    async fn send(&self, _: &Observation<Zone>, writes: &[Write<'_>], owner: Option<Uuid>) -> Result<Operation, DnsError> {
        let rejection = || DnsError::from(Provider::Google.refuse(&self.zone.observed.domain, Refusal::State("the change does not fit the zone")));
        let silence = || DnsError::from(ProviderError::TimedOut.unconfirmed());
        let fault = self.fault.lock().take();
        if let Some(Fault::Overtaken(set)) = &fault {
            self.put(STRANGER, set)?;
        }
        let replaced = |writes: &[Write<'_>]| writes.iter().filter_map(|write| write.current).map(|row| row.identity.id.clone()).collect::<BTreeSet<_>>();
        let at_keys = self.rows.lock().iter().filter(|row| writes.iter().any(|write| *write.key == row.observed.key)).map(|row| row.identity.id.clone()).collect::<BTreeSet<_>>();
        let is_exact = if self.capabilities.separate_records { replaced(writes).is_subset(&at_keys) } else { replaced(writes) == at_keys };
        let (count, width, answer) = match fault {
            Some(Fault::Rejection) => return Err(rejection()),
            _ if !is_exact => return Err(rejection()),
            Some(Fault::LostRequest) => return Err(silence()),
            Some(Fault::LostReply) => (writes.len(), usize::MAX, Err(silence())),
            Some(Fault::HalfWritten) => (1, usize::MAX, Err(silence())),
            Some(Fault::TornSet) => (1, 1, Err(silence())),
            Some(Fault::Overtaken(_)) | None => (writes.len(), usize::MAX, Ok(Operation::default())),
        };
        let written = writes.get(..count).unwrap_or_default();
        let gone = replaced(written);
        self.rows.lock().retain(|row| !gone.contains(&row.identity.id));
        let held = |set: &RecordSet| RecordSet::new(set.key().name.clone(), set.ttl(), set.values().iter().take(width).cloned());
        written.iter().filter_map(|write| write.desired.as_ref()).try_for_each(|set| self.put(owner, &held(set)?))?;
        answer
    }

    async fn authority(&self, _: &Observation<Zone>) -> Result<Vec<Observation<Record>>, DnsError> {
        let servers = record(&self.zone.observed.domain, "NS", 300, &["ns.example.net."])?;
        Ok(vec![row(None, &servers.key().clone(), Content::Set(servers))])
    }

    async fn set_ttl(&self, _: &Observation<Zone>, _: &Observation<Record>, _: u32) -> Result<Operation, ProviderError> { Ok(Operation::default()) }
}

#[derive(Debug)]
pub(crate) struct Publisher {
    pub(crate) zone: ZoneClient,
    pub(crate) stored: Publication,
}

impl Publisher {
    pub(crate) fn new(zone: ZoneClient, held: impl IntoIterator<Item = RecordSet>) -> Self {
        let stored = Publication::new(&zone, SHOP, held);
        Self { zone, stored }
    }

    pub(crate) async fn publish(&mut self, desired: impl IntoIterator<Item = RecordSet>) -> Result<(), DnsError> { self.publish_until(usize::MAX, desired).await }

    pub(crate) async fn prove(&mut self) -> Result<(), DnsError> {
        let [name, zone] = [format!("{PROOFS} TXT"), "example.com. NS".to_owned()].try_map(|key| key.parse::<RecordKey>().map(|key| key.name))?;
        self.stored = self.zone.challenge(SHOP, &ChallengeLocation { name, zone, aliases: Vec::new() }, ["apex", "wildcard"])?;
        let proofs = self.stored.records.clone();
        self.publish(proofs).await
    }

    pub(crate) async fn publish_until(&mut self, mut stores: usize, desired: impl IntoIterator<Item = RecordSet>) -> Result<(), DnsError> {
        let Self { zone, stored } = self;
        let revised = stored.clone().revised(desired);
        let store = async |stage: &Publication| {
            stores = stores.checked_sub(1).ok_or_else(|| ProviderError::TimedOut.unconfirmed())?;
            *stored = restored(stage)?;
            Ok::<_, DnsError>(())
        };
        let served = zone.publish(revised, WITHIN, store).await?;
        assert_eq!(served, *stored, "a program goes on with the value it stored last");
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct Call {
    desired: Vec<RecordSet>,
    faults: [Option<Fault>; 2],
    stores: usize,
}

impl Call {
    fn drawn() -> impl Strategy<Value = Self> {
        let stores = prop_oneof![3 => Just(usize::MAX), 1 => 0..6_usize];
        (record_sets(OURS), uniform2(Fault::drawn()), stores).prop_map(|(desired, faults, stores)| Self { desired, faults, stores })
    }

    fn beside_others() -> impl Strategy<Value = (Vec<RecordSet>, Vec<Self>)> {
        vec(Self::drawn(), 1..5).prop_flat_map(|calls| {
            let ours = calls.iter().flat_map(|call| call.desired.clone()).collect_vec();
            let most = ours.len().min(1);
            (prop_oneof![record_sets(THEIRS), subsequence(ours, 0..=most)], Just(calls))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn restored<T: Serialize + for<'text> Deserialize<'text>>(value: &T) -> Result<T, ProviderError> {
    T::deserialize(json!(value)).map_err(ProviderError::sdk(Provider::Google, "read what was stored"))
}

pub(crate) fn values<'set>(sets: impl IntoIterator<Item = &'set RecordSet>) -> BTreeSet<(RecordKey, Ttl, RData)> {
    sets.into_iter().flat_map(|set| set.values().iter().map(|value| (set.key().clone(), set.ttl(), value.clone()))).collect()
}

pub(crate) async fn held(zone: &ZoneClient) -> Result<BTreeSet<RecordSet>, DnsError> { zone.contents().await?.iter().map(|row| row.observed.set().cloned()).collect() }

fn row(owner: Option<Uuid>, key: &RecordKey, content: Content) -> Observation<Record> {
    let (id, ttl) = (Uuid::new_v4().to_string(), content.set().and_then(|set| set.ttl().seconds()));
    Observation::new(&id, &id, owner.map(Owner::Request), Condition::Ready, Record { key: key.clone(), ttl, content, native: Value::Null })
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn record(name: &str, kind: &str, seconds: u32, texts: &[&str]) -> Result<RecordSet, DnsError> { RecordSet::parse(name, kind, Ttl::Seconds(seconds), texts.iter().copied()) }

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

#[property_test]
fn a_zone_holds_what_others_and_the_last_call_put_there_whatever_stopped_earlier_calls(
    #[strategy = select(&KINDS[..])] kind: Capabilities,
    #[strategy = option::of(select(&KINDS[..]))] mirror: Option<Capabilities>,
    #[strategy = Call::beside_others()] history: (Vec<RecordSet>, Vec<Call>),
    #[strategy = any::<bool>()] is_carried: bool,
) {
    let (others, calls) = history;
    let excludes = |(set, other): (&RecordSet, &RecordSet)| {
        let (key, held) = (set.key(), other.key());
        key.name == held.name && (key == held || [key.kind, held.kind].contains(&RecordType::CNAME))
    };
    Builder::new_current_thread().enable_all().build()?.block_on(async {
        let (provider, mirror) = (InMemoryProvider::new(kind), mirror.map(InMemoryProvider::new));
        let mut moving = OptionFuture::from(mirror.clone().map(|mirror| Moving::between(Arc::clone(&provider), mirror))).await.transpose()?;
        let mut shop = match &moving {
            None => provider.publisher().await?,
            Some(moving) => moving.publisher([]),
        };
        let copies = iter::once(&provider).chain(&mirror).collect_vec();
        copies.iter().try_for_each(|copy| others.iter().try_for_each(|set| copy.put(STRANGER, set)))?;
        let theirs = values(&others);
        let mut seen = BTreeSet::new();
        let last = calls.last().map(|call| Call { faults: [None, None], stores: usize::MAX, ..call.clone() });
        for Call { desired, faults, stores } in calls.into_iter().chain(last) {
            let (before, expected) = (copies.iter().map(|copy| copy.contents()).collect_vec(), &theirs | &values(&desired));
            let is_contested = desired.iter().cartesian_product(&others).any(excludes);
            let is_undisturbed = stores == usize::MAX && iter::zip(&copies, &faults).all(|(_, fault)| fault.is_none());
            iter::zip(&copies, faults).for_each(|(copy, fault)| copy.fail(fault));
            let outcome = shop.publish_until(stores, desired).await;
            let is_refused = matches!(outcome, Err(DnsError::Refused { .. }));
            let known = theirs.iter().cloned().chain(values(shop.stored.sets())).map(|(key, _, value)| (key, value)).collect::<BTreeSet<_>>();
            let held = copies.iter().map(|copy| copy.contents()).collect_vec();
            prop_assert!(held.iter().all(|held| theirs.is_subset(held)), "a record of others is gone from {held:?}");
            let standing = held.iter().flatten().map(|(key, _, value)| (key.clone(), value.clone())).collect::<BTreeSet<_>>();
            prop_assert!(standing.is_subset(&known), "nobody knows whose record stands in {held:?}, only {known:?} was stored");
            prop_assert!(outcome.is_ok() == held.iter().all(|held| *held == expected) || outcome.is_err() && (is_refused || stores < usize::MAX), "{outcome:?} for {expected:?} in {held:?}");
            prop_assert!(outcome.is_ok() || !is_undisturbed || is_refused, "nothing stood against a call that ends with {outcome:?}");
            prop_assert!(is_refused == is_contested, "{outcome:?} for {expected:?} beside {others:?}");
            let is_current = shop.zone.changes(&shop.stored).await.is_ok_and(|changes| changes.is_empty());
            prop_assert!(is_refused || stores < usize::MAX || is_current == outcome.is_ok(), "{outcome:?}, and the publication counts as current: {is_current}");
            seen.extend(standing);
            let cached = shop.stored.former_answers().flat_map(|former| values([&former.records]));
            let stated = cached.chain(expected).map(|(key, _, value)| (key, value)).collect::<BTreeSet<_>>();
            prop_assert!(outcome.is_err() || seen.is_subset(&stated), "resolvers can still answer with {seen:?}, and the publication states {stated:?}");
            prop_assert!(held == before || !outcome.is_err_and(|error| error.is_rejected()), "a rejected call wrote {held:?}");
            OptionFuture::from(moving.as_mut().filter(|_| is_carried).map(Moving::settle)).await.transpose()?;
        }
        Ok::<_, TestCaseError>(())
    })?;
}

#[rstest]
#[case::after_a_rejection(SETS, Fault::Rejection, STRANGER, "192.0.2.1")]
#[case::after_a_lost_request(SETS, Fault::LostRequest, STRANGER, "192.0.2.2")]
#[case::marked_by_its_owner(OWNED_SETS, Fault::LostRequest, STRANGER, "192.0.2.1")]
#[case::unmarked_where_ours_would_be_marked(OWNED_SETS, Fault::LostRequest, None, "192.0.2.1")]
#[tokio::test]
async fn an_equal_record_is_replaced_only_if_a_lost_request_can_have_written_it(
    #[case] kind: Capabilities,
    #[case] fault: Fault,
    #[case] owner: Option<Uuid>,
    #[case] address: &str,
    #[values(false, true)] separate_records: bool,
) -> Outcome {
    let provider = InMemoryProvider::new(Capabilities { separate_records, ..kind });
    let mut shop = provider.publisher().await?;
    let [sent, next, standing] = ["192.0.2.1", "192.0.2.2", address].try_map(|address| record(HOST, "A", 300, &[address]))?;
    provider.fail(fault);
    assert_matches!(shop.publish([sent.clone()]).await, Err(DnsError::Provider(_)));
    provider.put(owner, &sent)?;
    let outcome = shop.publish([next.clone()]).await;
    assert_eq!((outcome.is_ok(), provider.contents()), (standing == next, values([&standing])), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_rejected_change_after_an_interrupted_one_says_that_a_part_of_the_former_stands() -> Outcome {
    let provider = InMemoryProvider::new(OWNED_RECORDS);
    let mut shop = provider.publisher().await?;
    let [sent, next] = ["192.0.2.1", "192.0.2.2"].try_map(|address| record(HOST, "A", 300, &[address]))?;
    assert_matches!(shop.publish_until(1, [sent.clone()]).await, Err(DnsError::Provider(_)));
    provider.fail(Fault::Rejection);
    assert_matches!(shop.publish([next]).await, Err(DnsError::Partial { .. }), "nobody may count the name as free");
    assert_eq!(provider.contents(), values([&sent]));
    shop.publish([]).await?;
    assert_eq!(provider.contents(), BTreeSet::new());
    Ok(())
}

// --- [OTHER_OWNERS]

#[rstest]
#[case::an_edited_record("A", "192.0.2.9", "A", "192.0.2.1", Ttl::Seconds(300))]
#[case::an_alias_beside_text("TXT", "theirs", "CNAME", "shop.example.net.", Ttl::Seconds(300))]
#[case::a_direct_address_of_the_other_family("AAAA", "2001:db8::1", "A", "192.0.2.1", Ttl::Proxied)]
#[tokio::test]
async fn a_name_that_others_hold_is_refused_by_its_key(#[case] held_kind: &str, #[case] held: &str, #[case] kind: &str, #[case] text: &str, #[case] ttl: Ttl) -> Outcome {
    let provider = InMemoryProvider::new(Capabilities { proxies: true, ..OWNED_RECORDS });
    provider.put(STRANGER, &record(HOST, held_kind, 300, &[held])?)?;
    let (before, desired) = (provider.contents(), RecordSet::parse(HOST, kind, ttl, [text])?);
    let refused = provider.publisher().await?.publish([desired.clone()]).await;
    assert_matches!(refused, Err(DnsError::Refused { subject, .. }) if subject.starts_with(&desired.key().to_string()));
    assert_eq!(provider.contents(), before);
    Ok(())
}

#[tokio::test]
async fn a_record_somebody_changes_before_our_write_keeps_that_change() -> Outcome {
    let provider = InMemoryProvider::new(SETS);
    let mut shop = provider.publisher().await?;
    shop.publish([record(HOST, "A", 300, &["192.0.2.1"])?]).await?;
    let edited = record(HOST, "A", 300, &["198.51.100.1"])?;
    provider.fail(Fault::Overtaken(edited.clone()));
    assert_matches!(shop.publish([record(HOST, "A", 300, &["192.0.2.2"])?]).await, Err(DnsError::Refused { subject, .. }) if subject == edited.key().to_string());
    assert_eq!(provider.contents(), values([&edited]));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn one_of_two_publishers_leaves_a_name_to_the_other(#[values(RECORDS, OWNED_RECORDS)] kind: Capabilities) -> Outcome {
    let provider = InMemoryProvider::new(kind);
    let mut shop = provider.publisher().await?;
    let other = record(HOST, "A", 300, &["198.51.100.1"])?;
    provider.fail(Fault::Overtaken(other.clone()));
    shop.publish([record(HOST, "A", 300, &["192.0.2.1"])?]).await?;
    assert_matches!(shop.zone.changes(&shop.stored).await, Err(DnsError::Refused { .. }), "visitors reach the addresses of both");
    let alias = record(HOST, "CNAME", 300, &["shop.example.net."])?;
    assert_matches!(shop.publish([alias]).await, Err(DnsError::Refused { .. }), "the other address leaves no room for an alias");
    shop.publish([]).await?;
    assert_eq!(provider.contents(), values([&other]));
    Ok(())
}

#[tokio::test]
async fn a_publication_does_not_go_on_in_a_zone_that_was_made_again() -> Outcome {
    let [former, current] = [SETS; 2].map(InMemoryProvider::new);
    let mut shop = former.publisher().await?;
    shop.zone = current.client().await?;
    assert_matches!(shop.publish([record(HOST, "A", 300, &["192.0.2.1"])?]).await, Err(DnsError::Refused { .. }));
    assert_eq!(current.contents(), BTreeSet::new());
    Ok(())
}

// --- [CHALLENGES]

#[rstest]
#[case::beside_a_text(&["theirs"])]
#[case::beside_a_text_that_comes_meanwhile(&["theirs", "neighbour"])]
#[tokio::test]
async fn proofs_leave_the_text_of_others_with_its_values_and_lifetime(#[case] others: &[&str], #[values(SETS, OWNED_RECORDS)] kind: Capabilities) -> Outcome {
    let provider = InMemoryProvider::new(Capabilities { ttl: TtlLimits { minimum: 60, .. }, ..kind });
    let [before, others] = [&["theirs"][..], others].try_map(|texts| record(PROOFS, "TXT", 3_600, texts))?;
    provider.put(STRANGER, &before)?;
    provider.fail((before != others).then(|| Fault::Overtaken(others.clone())));
    let mut shop = provider.publisher().await?;
    shop.prove().await?;
    let proofs = record(PROOFS, "TXT", if kind.separate_records { 60 } else { 3_600 }, &["apex", "wildcard"])?;
    assert_eq!(provider.contents(), values([&others, &proofs]), "both proofs stand beside {others:?}");
    shop.publish([]).await?;
    assert_eq!(provider.contents(), values([&others]));
    Ok(())
}

// --- [CACHE_EXPIRY]

#[rstest]
#[case::lifetime_lowered(&[("A", Ttl::Seconds(3_600), "192.0.2.1"), ("A", Ttl::Seconds(300), "192.0.2.1")], None)]
#[case::moved_after_it_was_lowered(&[("A", Ttl::Seconds(3_600), "192.0.2.1"), ("A", Ttl::Seconds(300), "192.0.2.1"), ("A", Ttl::Seconds(300), "192.0.2.2")], Some(3_660))]
#[case::shorter_than_browsers_hold(&[("A", Ttl::Seconds(5), "192.0.2.1"), ("A", Ttl::Seconds(5), "192.0.2.2")], Some(65))]
#[case::behind_the_proxy(&[("A", Ttl::Seconds(600), "192.0.2.1"), ("CNAME", Ttl::Proxied, "one.example.net.")], Some(660))]
#[case::proxy_retargeted(&[("CNAME", Ttl::Proxied, "one.example.net."), ("CNAME", Ttl::Proxied, "two.example.net.")], None)]
#[case::out_of_the_proxy(&[("CNAME", Ttl::Proxied, "one.example.net."), ("A", Ttl::Seconds(600), "192.0.2.1")], Some(360))]
#[tokio::test]
async fn a_browser_can_hold_a_former_answer_for_a_minute_beyond_its_longest_lifetime(#[case] steps: &[(&str, Ttl, &str)], #[case] seconds: Option<u64>) -> Outcome {
    let mut shop = InMemoryProvider::new(Capabilities { proxies: true, ..SETS }).publisher().await?;
    let start = Timestamp::now();
    for &(kind, ttl, text) in steps {
        shop.publish([RecordSet::parse(HOST, kind, ttl, [text])?]).await?;
    }
    let until = shop.stored.cached_until();
    let replaced = until.zip(seconds).map(|(until, seconds)| until - Duration::from_secs(seconds));
    assert_eq!(until.is_some(), seconds.is_some(), "{until:?}");
    assert!(replaced.is_none_or(|replaced| (start..=Timestamp::now()).contains(&replaced)), "{until:?} is not {seconds:?} seconds after the last change");
    Ok(())
}
