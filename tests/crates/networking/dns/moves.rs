use core::{assert_matches, slice::from_ref};
use std::{collections::BTreeSet, sync::Arc};

use hickory_resolver::proto::rr::Name;
use proptest::prelude::any;
use proptest::sample::select;
use proptest::{option, prop_assert_eq, property_test, test_runner::TestCaseError};
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::Builder;
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, TtlLimits, Unsupported};
use zirbana_dns::challenges::ChallengeLocation;
use zirbana_dns::moves::{Comparison, Copies, Move, MoveClient, Stage};
use zirbana_dns::records::{RecordKey, RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, ZoneProvider, zones::Visibility};

use crate::publications::{DOMAIN, Fault, HOST, InMemoryProvider, OURS, SHOP, STRANGER, THEIRS, WITHIN, marked_types, record, record_sets, values};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOOKS: usize = 10;

async fn begin(source: Capabilities, destination: Capabilities) -> Result<(Copies<Arc<InMemoryProvider>>, MoveClient, Move), DnsError> {
    let providers = Copies { source, destination }.map(|capabilities| InMemoryProvider::new(DOMAIN, Visibility::Private, &[], capabilities));
    let start = Move::new(&providers.source.client().await?, &providers.destination.client().await?).await?;
    let client = MoveClient::new(providers.clone().map(|provider| provider as Arc<dyn ZoneProvider>), None)?;
    Ok((providers, client, start))
}

fn kinds((separate_records, marks_records): (bool, bool)) -> Capabilities { Capabilities { marked_types: marked_types(marks_records), separate_records, ..Capabilities::default() } }

async fn settled(client: &MoveClient, record: Move) -> Outcome<Comparison> {
    let mut stored = json!(record);
    for _ in 0..LOOKS {
        let current = Move::deserialize(&stored)?;
        let comparison = client.compare(&current).await?;
        if comparison.due.is_empty() {
            return Ok(comparison);
        }
        stored = json!(comparison.record);
        if comparison.record == current {
            match client.apply(&comparison).await {
                Ok(()) | Err(DnsError::Provider(_)) => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Err(format!("the copies still differ after {LOOKS} looks: {stored}").into())
}

async fn publish(client: &MoveClient, publications: Copies<Publication>) -> Outcome<(Copies<Publication>, Copies<Result<Publication, DnsError>>)> {
    let mut stored = json!(publications);
    let record = async |stage: &Copies<Publication>| {
        stored = json!(stage);
        Ok(())
    };
    let outcomes = client.publish(&publications, WITHIN, record).await;
    Ok((Copies::deserialize(stored)?, outcomes))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OTHER_OWNERS]

#[property_test]
fn an_edit_follows_visitors_and_one_made_elsewhere_is_named_and_stays(
    #[strategy = (any::<bool>(), any::<bool>())] kind: (bool, bool),
    #[strategy = record_sets(OURS)] former: Vec<RecordSet>,
    #[strategy = record_sets(OURS)] visited: Vec<RecordSet>,
    #[strategy = option::of(record_sets(THEIRS))] elsewhere: Option<Vec<RecordSet>>,
    #[strategy = select(vec![Stage::Staging, Stage::Draining { lifetime: WITHIN, until: None }])] stage: Stage,
    #[strategy = option::of(select(vec![Fault::Rejection, Fault::LostRequest, Fault::LostReply, Fault::HalfWritten, Fault::TornSet]))] fault: Option<Fault>,
) {
    let runtime = Builder::new_current_thread().enable_all().build()?;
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

    let settlement: Outcome<_> = runtime.block_on(async {
        let (providers, client, start) = begin(kinds(kind), kinds(kind)).await?;
        let (leading, following) = if stage == Stage::Staging { (&providers.source, &providers.destination) } else { (&providers.destination, &providers.source) };
        leading.replace(&visited)?;
        following.replace(&unvisited)?;
        fault.into_iter().for_each(|fault| following.fail(fault));
        let comparison = settled(&client, Move { records: former.iter().cloned().collect(), stage, ..start }).await?;
        Ok((leading.contents(), following.contents(), comparison))
    });
    let (leading, following, comparison) = settlement.map_err(|error| TestCaseError::fail(error.to_string()))?;
    prop_assert_eq!(leading, values(&visited), "nothing writes where visitors go");
    prop_assert_eq!(following, expected, "{:?} became {:?} for visitors and {:?} elsewhere", former, visited, unvisited);
    let diverged = comparison.diverged.iter().filter_map(|error| if let DnsError::Diverged { key, .. } = error { Some(key.clone()) } else { None });
    prop_assert_eq!(diverged.collect::<BTreeSet<_>>(), named);
}

#[tokio::test]
async fn a_copy_without_a_proxy_keeps_the_lifetime_of_a_record_and_refuses_a_proxied_one() -> Outcome {
    let (providers, client, start) = begin(Capabilities { proxies: true, ..Capabilities::default() }, Capabilities::default()).await?;
    let automatic = RecordSet::parse(HOST, "A", Ttl::Automatic, ["192.0.2.1"])?;
    let proxied = record("shop.example.com", "CNAME", 300, &["shop.example.net."])?.proxied()?;
    providers.source.replace(&[automatic.clone(), proxied.clone()])?;
    let comparison = settled(&client, start).await?;
    assert_matches!(comparison.refused.as_slice(), [DnsError::Unsupported { key, reason: Unsupported::Proxy, .. }] if key == proxied.key());
    assert_eq!(providers.destination.contents(), values(&[automatic.clone().with_ttl(Ttl::Seconds(300))?]), "an automatic lifetime is 300 seconds");

    let returning = Move { stage: Stage::Draining { lifetime: WITHIN, until: None }, ..comparison.record };
    let moved = record(HOST, "A", 300, &["192.0.2.2"])?;
    providers.source.replace(from_ref(&automatic))?;
    providers.destination.replace(from_ref(&moved))?;
    settled(&client, returning).await?;
    assert_eq!(providers.source.contents(), values(from_ref(&moved)), "the automatic record counts as the one that was copied");
    Ok(())
}

// --- [PUBLICATIONS]

#[rstest]
#[tokio::test]
async fn each_copy_keeps_its_own_outcome_of_a_change(
    #[values(Fault::Rejection, Fault::LostRequest, Fault::HalfWritten)] fault: Fault,
    #[values((false, false), (true, true))] kind: (bool, bool),
) -> Outcome {
    let (providers, client, start) = begin(kinds(kind), kinds(kind)).await?;
    let (former, desired) = (record(HOST, "A", 300, &["192.0.2.1"])?, [record(HOST, "A", 300, &["192.0.2.2"])?, record("api.example.com", "A", 300, &["192.0.2.2"])?]);
    providers.source.put(SHOP, &former)?;
    providers.destination.put(None::<Uuid>, &former)?;
    let publication = Publication::new(providers.source.client().await?.zone().clone(), SHOP, [former]);
    let is_rejected = matches!(fault, Fault::Rejection);
    providers.source.fail(fault);
    let (stored, outcomes) = publish(&client, client.revised(&client.copied(&start, &publication)?, &desired)).await?;
    assert_matches!((&outcomes.source, &outcomes.destination), (Err(_), Ok(served)) if *served == stored.destination);
    assert_eq!(providers.destination.contents(), values(&desired), "a failure at one copy keeps no change from the other");
    assert_eq!(matches!(stored.source.stage, zirbana_dns::Stage::Unsent { .. }), is_rejected, "a rejection alone says that nothing was written");

    providers.destination.fail(Fault::Rejection);
    publish(&client, stored).await?.1.transpose()?;
    assert_eq!(providers.source.contents(), values(&desired), "the next call writes what is left, and nothing where the change stands");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_publication_keeps_what_the_move_copied_before_it(#[values((false, false), (false, true), (true, false), (true, true))] kind: (bool, bool)) -> Outcome {
    let (providers, client, start) = begin(kinds(kind), kinds(kind)).await?;
    let publication = Publication::new(providers.source.client().await?.zone().clone(), SHOP, []);
    let revise = |publications: &Copies<Publication>, address: &str| Ok::<_, DnsError>(client.revised(publications, &[record(HOST, "A", 300, &[address])?]));
    providers.destination.fail(Fault::LostRequest);
    let (stored, outcomes) = publish(&client, revise(&client.copied(&start, &publication)?, "192.0.2.1")?).await?;
    assert_matches!((outcomes.source, outcomes.destination), (Ok(_), Err(_)));
    settled(&client, start).await?;
    let published = publish(&client, stored).await?.1.transpose()?;
    let moved = publish(&client, revise(&published, "192.0.2.2")?).await?.1.transpose()?;
    assert_eq!([providers.source.contents(), providers.destination.contents()], [values(&moved.source.records), values(&moved.destination.records)]);
    publish(&client, client.revised(&moved, &[])).await?.1.transpose()?;
    assert_eq!([providers.source.contents(), providers.destination.contents()], [const { BTreeSet::new() }; 2]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_equal_record_neither_copy_wrote_stays_with_its_owner(#[values((false, false), (false, true), (true, false), (true, true))] kind: (bool, bool)) -> Outcome {
    let (providers, client, start) = begin(kinds(kind), kinds(kind)).await?;
    let (former, desired) = (record("api.example.com", "A", 300, &["192.0.2.1"])?, record(HOST, "A", 300, &["192.0.2.1"])?);
    for provider in [&providers.source, &providers.destination] {
        provider.replace(&[former.clone(), desired.clone()])?;
    }
    let publication = Publication::new(providers.source.client().await?.zone().clone(), SHOP, [former.clone()]);
    let (stored, outcomes) = publish(&client, client.revised(&client.copied(&start, &publication)?, &[former.clone(), desired.clone()])).await?;
    assert_matches!((outcomes.source, outcomes.destination), (Err(DnsError::Refused { .. }), Err(DnsError::Refused { .. })), "nobody sent it");
    let later = publish(&client, client.revised(&stored, from_ref(&former))).await?.1.transpose()?;
    assert_eq!([&later.source.records, &later.destination.records], [&BTreeSet::from([former.clone()]); 2]);
    let held = values([&former, &desired]);
    assert_eq!([&providers.source.contents(), &providers.destination.contents()], [&held; 2]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_proof_stands_in_both_copies_beside_the_text_of_others(#[values(&[], &["theirs"])] held: &[&str]) -> Outcome {
    const NAME: &str = "_acme-challenge.example.com.";
    let ttl = TtlLimits { minimum: 60, ..TtlLimits::default() };
    let (providers, client, start) = begin(Capabilities { ttl, ..kinds((true, true)) }, kinds((false, false))).await?;
    let others = if held.is_empty() { Vec::new() } else { vec![record(NAME, "TXT", 3_600, held)?] };
    for provider in [&providers.source, &providers.destination] {
        others.iter().try_for_each(|set| provider.put(STRANGER, set))?;
    }
    let location = ChallengeLocation { name: Name::from_ascii(NAME)?, zone: Name::from_ascii("example.com.")?, aliases: Vec::new() };
    let proven = publish(&client, client.challenge(&start, SHOP, &location, ["apex", "wildcard"])?).await?.1.transpose()?;
    let texts = [&providers.source, &providers.destination].map(|provider| provider.contents().into_iter().map(|(_, _, text)| text).collect::<BTreeSet<_>>());
    let expected = record(NAME, "TXT", 60, &[held, &["apex", "wildcard"]].concat())?;
    assert_eq!(texts.each_ref(), [expected.values(); 2]);
    let comparison = client.compare(&start).await?;
    assert_eq!((comparison.due.len(), comparison.diverged.len()), (0, usize::from(!held.is_empty())), "alone at their name, the proofs have one lifetime in both copies");
    publish(&client, client.revised(&proven, &[])).await?.1.transpose()?;
    assert_eq!([providers.source.contents(), providers.destination.contents()], [values(&others), values(&others)]);
    Ok(())
}
