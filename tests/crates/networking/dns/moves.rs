use core::{assert_matches, slice::from_ref};
use std::{collections::BTreeSet, sync::Arc};

use proptest::sample::select;
use proptest::{option, prop_assert_eq, property_test, test_runner::TestCaseError};
use rstest::rstest;
use tokio::runtime::Builder;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, TtlLimits, Unsupported};
use zirbana_dns::moves::{Copies, Move, MoveClient, Stage};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::{DnsError, ZoneProvider};

use crate::publications::{Fault, HOST, InMemoryProvider, KINDS, OURS, OWNED_RECORDS, OWNED_SETS, PROOFS, Publisher, RECORDS, SETS, SHOP, THEIRS, record, record_sets, restored, values};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Moving {
    pub(crate) providers: Copies<Arc<InMemoryProvider>>,
    pub(crate) client: MoveClient,
    pub(crate) current: Move,
}

impl Moving {
    pub(crate) async fn between(source: Arc<InMemoryProvider>, destination: Arc<InMemoryProvider>) -> Result<Self, DnsError> {
        let providers = Copies { source, destination };
        let client = MoveClient::new(providers.clone().map(|provider| provider as Arc<dyn ZoneProvider>), None)?;
        let [source, destination] = [&providers.source, &providers.destination].map(|provider| Some(provider.zone.identity.id.as_str()));
        let current = client.begin(&providers.source.zone.observed.domain, Copies { source, destination }).await?;
        Ok(Self { providers, client, current })
    }

    async fn of(kind: Capabilities) -> Result<Self, DnsError> { Self::between(InMemoryProvider::new(kind), InMemoryProvider::new(kind)).await }

    pub(crate) fn publisher(&self, held: impl IntoIterator<Item = RecordSet>) -> Publisher { Publisher::new(self.client.publisher(&self.current), held) }

    pub(crate) async fn settle(&mut self) -> Result<Vec<DnsError>, DnsError> {
        const LOOKS: usize = 10;
        for _ in 0..LOOKS {
            let comparison = self.client.compare(&self.current).await?;
            let is_stored = comparison.record == self.current;
            self.current = restored(&comparison.record)?;
            if comparison.due.is_empty() {
                return Ok(comparison.obstacles);
            }
            if is_stored
                && let Err(error) = self.client.apply(&comparison).await
                && !matches!(error, DnsError::Provider(_))
            {
                return Err(error);
            }
        }
        Err(ProviderError::TimedOut.into())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OTHER_OWNERS]

#[property_test]
fn an_edit_follows_visitors_and_one_made_elsewhere_is_named_and_stays(
    #[strategy = select(&KINDS[..])] kind: Capabilities,
    #[strategy = record_sets(OURS)] former: Vec<RecordSet>,
    #[strategy = record_sets(OURS)] visited: Vec<RecordSet>,
    #[strategy = option::of(record_sets(THEIRS))] elsewhere: Option<Vec<RecordSet>>,
    #[strategy = select(vec![Stage::Staging, Stage::Draining { until: None }])] stage: Stage,
    #[strategy = Fault::drawn()] fault: Option<Fault>,
) {
    let unvisited = elsewhere.unwrap_or_else(|| former.clone());
    let at = |sets: &[RecordSet], key: &RecordKey| sets.iter().find(|set| set.key() == key).cloned();
    let keys = [&former, &visited, &unvisited].into_iter().flatten().map(|set| set.key().clone()).collect::<BTreeSet<_>>();
    let is_emptied = visited.is_empty() && !former.is_empty();
    let is_named = |key: &&RecordKey| {
        let held = at(&unvisited, key);
        held != at(&visited, key) && (is_emptied || held != at(&former, key))
    };
    let named = keys.iter().filter(is_named).cloned().collect::<BTreeSet<_>>();
    let stays = |set: &&RecordSet| named.iter().any(|key| key.name == set.key().name);
    let expected = values(unvisited.iter().filter(stays).chain(visited.iter().filter(|set| !stays(set))));

    Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut moving = Moving::of(kind).await?;
        let Copies { source, destination } = moving.providers.clone();
        let [leading, following] = if stage == Stage::Staging { [source, destination] } else { [destination, source] };
        leading.replace(&visited)?;
        following.replace(&unvisited)?;
        following.fail(fault);
        moving.current = Move { records: former.iter().cloned().collect(), stage, ..moving.current };
        let obstacles = moving.settle().await?;
        prop_assert_eq!(leading.contents(), values(&visited), "nothing writes where visitors go");
        prop_assert_eq!(following.contents(), expected, "{:?} became {:?} for visitors and {:?} elsewhere", former, visited, unvisited);
        let diverged = obstacles.iter().filter_map(|error| if let DnsError::Diverged { key, .. } = error { Some(key.clone()) } else { None });
        prop_assert_eq!(diverged.collect::<BTreeSet<_>>(), named);
        Ok::<_, TestCaseError>(())
    })?;
}

#[tokio::test]
async fn a_copy_without_a_proxy_keeps_the_lifetime_of_a_record_and_refuses_a_proxied_one() -> Outcome {
    let mut moving = Moving::between(InMemoryProvider::new(Capabilities { proxies: true, ..SETS }), InMemoryProvider::new(SETS)).await?;
    let Copies { source, destination } = moving.providers.clone();
    let automatic = RecordSet::parse(HOST, "A", Ttl::Automatic, ["192.0.2.1"])?;
    let proxied = RecordSet::parse("shop.example.com", "CNAME", Ttl::Proxied, ["shop.example.net."])?;
    source.replace(&[automatic.clone(), proxied.clone()])?;
    assert_matches!(moving.settle().await?.as_slice(), [DnsError::Unsupported { key, reason: Unsupported::Proxy, .. }] if key == proxied.key());
    assert_eq!(destination.contents(), values([&automatic.clone().with_ttl(Ttl::Seconds(300))?]), "an automatic lifetime is 300 seconds");

    moving.current.stage = Stage::Draining { until: None };
    let moved = record(HOST, "A", 300, &["192.0.2.2"])?;
    source.replace(from_ref(&automatic))?;
    destination.replace(from_ref(&moved))?;
    moving.settle().await?;
    assert_eq!(source.contents(), values([&moved]), "the automatic record counts as the one that was copied");
    Ok(())
}

// --- [PUBLICATIONS]

#[rstest]
#[tokio::test]
async fn a_copy_keeps_its_change_when_the_other_one_fails(
    #[values(Fault::Rejection, Fault::LostRequest, Fault::HalfWritten)] fault: Fault,
    #[values(SETS, OWNED_RECORDS)] kind: Capabilities,
) -> Outcome {
    let moving = Moving::of(kind).await?;
    let Copies { source, destination } = &moving.providers;
    let (former, desired) = (record(HOST, "A", 300, &["192.0.2.1"])?, [record(HOST, "A", 300, &["192.0.2.2"])?, record("api.example.com", "A", 300, &["192.0.2.2"])?]);
    source.put(Some(SHOP), &former)?;
    destination.put(None, &former)?;
    let mut shop = moving.publisher([former]);
    source.fail(fault);
    assert_matches!(shop.publish(desired.clone()).await, Err(DnsError::Partial { .. }), "one of the copies was written");
    assert_eq!((destination.contents(), shop.zone.is_current(&shop.stored).await?), (values(&desired), false));

    destination.fail(Fault::Rejection);
    shop.publish(desired.clone()).await?;
    assert_eq!(source.contents(), values(&desired), "the next call writes what is left, and nothing where the change stands");
    assert!(shop.zone.is_current(&shop.stored).await?);
    Ok(())
}

#[tokio::test]
async fn an_automatic_lifetime_is_300_seconds_in_both_copies_and_refused_where_the_zone_stands_alone() -> Outcome {
    let moving = Moving::of(SETS).await?;
    let Copies { source, destination } = &moving.providers;
    let [automatic, explicit] = [Ttl::Automatic, Ttl::Seconds(300)].try_map(|ttl| RecordSet::parse(HOST, "A", ttl, ["192.0.2.1"]))?;
    let alone = Publisher::new(source.client().await?, []).publish([automatic.clone()]).await;
    assert_matches!(alone, Err(DnsError::Unsupported { reason: Unsupported::AutomaticTtl, .. }));
    moving.publisher([]).publish([automatic]).await?;
    assert_eq!([source.contents(), destination.contents()], [values([&explicit]), values([&explicit])]);
    Ok(())
}

#[tokio::test]
async fn a_name_with_an_automatic_lifetime_goes_on_in_another_copy_that_knows_such_lifetimes() -> Outcome {
    let mut moving = Moving::of(Capabilities { ttl: TtlLimits { automatic: true, .. }, ..OWNED_RECORDS }).await?;
    let Copies { source, destination } = moving.providers.clone();
    let [former, desired] = ["192.0.2.1", "192.0.2.2"].try_map(|address| RecordSet::parse(HOST, "A", Ttl::Automatic, [address]))?;
    let mut shop = Publisher::new(source.client().await?, []);
    shop.publish([former]).await?;
    moving.settle().await?;
    shop.zone = moving.client.publisher(&moving.current);
    shop.publish([desired.clone()]).await?;
    assert_eq!([source.contents(), destination.contents()], [values([&desired]), values([&desired])], "the copy that the move made for 300 seconds is ours");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_record_that_was_sent_is_ours_where_the_move_brings_it(#[values(SETS, OWNED_SETS, RECORDS, OWNED_RECORDS)] kind: Capabilities) -> Outcome {
    let mut moving = Moving::of(kind).await?;
    let Copies { source, destination } = moving.providers.clone();
    let mut shop = moving.publisher([]);
    let [first, second] = ["192.0.2.1", "192.0.2.2"].try_map(|address| record(HOST, "A", 300, &[address]))?;
    destination.fail(Fault::LostRequest);
    assert_matches!(shop.publish([first.clone()]).await, Err(DnsError::Partial { .. }));
    moving.settle().await?;
    assert_eq!(destination.contents(), values([&first]), "the move brings the record without the mark of its owner");
    for desired in [vec![first], vec![second], Vec::new()] {
        shop.publish(desired.clone()).await?;
        assert_eq!([source.contents(), destination.contents()], [values(&desired), values(&desired)]);
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_equal_record_neither_copy_wrote_stays_with_its_owner(#[values(SETS, OWNED_SETS, RECORDS, OWNED_RECORDS)] kind: Capabilities) -> Outcome {
    let moving = Moving::of(kind).await?;
    let Copies { source, destination } = &moving.providers;
    let held = [record("api.example.com", "A", 300, &["192.0.2.1"])?, record(HOST, "A", 300, &["192.0.2.1"])?];
    source.replace(&held)?;
    destination.replace(&held)?;
    let [former, _] = &held;
    let mut shop = moving.publisher([former.clone()]);
    assert_matches!(shop.publish(held.clone()).await, Err(DnsError::Refused { .. }), "nobody sent it");
    shop.publish([former.clone()]).await?;
    assert_eq!([source.contents(), destination.contents()], [values(&held), values(&held)]);
    Ok(())
}

#[tokio::test]
async fn proofs_stand_in_both_copies_for_the_longer_of_their_shortest_lifetimes() -> Outcome {
    let moving = Moving::between(InMemoryProvider::new(Capabilities { ttl: TtlLimits { minimum: 60, .. }, ..OWNED_RECORDS }), InMemoryProvider::new(SETS)).await?;
    let Copies { source, destination } = &moving.providers;
    let (mut shop, proofs) = (moving.publisher([]), record(PROOFS, "TXT", 60, &["apex", "wildcard"])?);
    shop.prove().await?;
    assert_eq!([source.contents(), destination.contents()], [values([&proofs]), values([&proofs])]);
    shop.publish([]).await?;
    assert_eq!([source.contents(), destination.contents()], [const { BTreeSet::new() }; 2]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_proof_from_before_the_move_is_taken_back_at_the_destination(#[values(SETS, OWNED_SETS, RECORDS, OWNED_RECORDS)] kind: Capabilities) -> Outcome {
    let mut moving = Moving::of(kind).await?;
    let Copies { source, destination } = moving.providers.clone();
    let mut shop = Publisher::new(source.client().await?, []);
    shop.prove().await?;
    moving.settle().await?;
    assert_eq!(destination.contents(), source.contents(), "the move brings the proofs");
    let zone = destination.client().await?;
    let stored = shop.stored.carried(zone.zone());
    Publisher { zone, stored }.publish([]).await?;
    assert_eq!(destination.contents(), BTreeSet::new());
    Ok(())
}

#[rstest]
#[case::published_during_the_move(true)]
#[case::copied_by_the_move(false)]
#[tokio::test]
async fn a_publication_goes_on_at_the_destination_once_the_move_is_over(#[case] is_mirrored: bool) -> Outcome {
    let mut moving = Moving::of(SETS).await?;
    let Copies { source, destination } = moving.providers.clone();
    let [former, desired] = ["192.0.2.1", "192.0.2.2"].try_map(|address| record(HOST, "A", 300, &[address]))?;
    let mut shop = if is_mirrored { moving.publisher([]) } else { Publisher::new(source.client().await?, []) };
    shop.publish([former]).await?;
    moving.settle().await?;
    let mut arrived = Publisher { zone: destination.client().await?, stored: shop.stored.carried(&moving.current.zones.destination) };
    arrived.publish([desired.clone()]).await?;
    assert_eq!(destination.contents(), values([&desired]), "the copied record counts as ours");
    Ok(())
}
