use core::{assert_matches, pin::pin, time::Duration};
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::StreamExt;
use object_store::{Error, path::Path};
use rstest::rstest;
use tokio::time::{sleep, timeout};
use zirbana_faults::{Failpoint, Fault, SweepError, sweep};
use zirbana_state::{Document, Partition, Scope, StateFailure, Store};
use zirbana_state_tests::{Access, Memory, holder, over};

use crate::{begun, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: Duration = Duration::from_secs(5);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn publish(document: &Document<BTreeSet<u8>>, id: u8) -> Result<(), StateFailure> { document.revise(|published| (published.unwrap_or_default().into_iter().chain([id]).collect(), ())).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVISIONS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn each_revision_builds_on_the_one_before_and_counts_once_whatever_is_lost(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::DelayedRequest, Fault::Cancellation)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let published = begun(&memory).await?.document::<Vec<usize>>("published");
        let appending = async |document: &Document<Vec<usize>>, writer: usize| {
            let appended = document.revise(|published| {
                let published = published.unwrap_or_default();
                let place = published.len();
                ([published, vec![writer]].concat(), place)
            });
            appended.await
        };
        let (first, second) = point.preempt(appending(&over(memory.behind(point)).document("published"), 0), appending(&published, 1)).await;
        let (left, told) = (published.read().await?.unwrap_or_default(), [first.and_then(Result::ok), Some(second?)]);
        for (writer, place) in told.into_iter().enumerate() {
            let counted = left.iter().enumerate().filter(|(_, entry)| **entry == writer).map(|(at, _)| at).collect::<Vec<_>>();
            assert!(place.map_or(point.is_reached() && counted.len() < 2, |place| counted == [place]), "{point} {writer} of {left:?} was told {place:?}");
        }
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_removal_takes_what_it_saw_and_nothing_later_and_is_finished_by_the_next(
    #[values(Fault::LostRequest, Fault::DelayedRequest, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let environment = begun(&memory).await?;
        let document = environment.document::<BTreeSet<u8>>("published");
        publish(&document, 0).await?;
        let appending = document.revise(|published| {
            let published = published.unwrap_or_default();
            let is_later = !published.contains(&0);
            (published.into_iter().chain([1]).collect(), is_later)
        });
        let (removed, is_later) = point.preempt(over(memory.behind(point)).document::<BTreeSet<u8>>("published").remove(), appending).await;
        let (left, is_later) = (document.read().await?.unwrap_or_default(), is_later?);
        assert!((left.contains(&1) || !is_later) && !(left.contains(&0) && matches!(removed, Some(Ok(())))), "{point} left {left:?} after {removed:?}");
        sleep(environment.lease * 2).await;
        for named in environment.documents::<BTreeSet<u8>>().await?.values() {
            named.remove().await?;
        }
        assert_eq!(object_count(&environment).await?, 0, "{point} after the next removal");
        publish(&document, 2).await?;
        assert_eq!(document.read().await?, Some(BTreeSet::from([2])), "{point}");
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_program_publishes_and_begins_anew_with_access_to_its_own_document_alone() -> Result<(), StateFailure> {
    const OWN: &str = "shop/production/documents/published/head";
    let (memory, point) = (Memory::default(), Fault::CrashBefore.at(2));
    let restricted = memory.clone().admitting(|key, access| {
        let is_admitted = access == Access::Read || key.as_ref() == OWN;
        is_admitted.ok_or_else(|| Error::PermissionDenied { path: key.to_string(), source: "the credential does not reach it".into() })
    });
    let document = over(restricted).document("published");
    publish(&document, 1).await?;
    let earlier = over(memory.clone()).time().await?;
    sleep(INTERVAL).await;
    publish(&document, 2).await?;
    let dated = document.read_dated().await?.map(|(at, published)| (at.duration_since(earlier).unsigned_abs(), published));
    assert_eq!(dated, Some((INTERVAL, BTreeSet::from([1, 2]))), "by the clock of the store");
    assert_matches!(point.run(over(memory.behind(&point)).document::<BTreeSet<u8>>("published").remove()).await, None, "it dies before it deletes");
    assert_eq!(document.read().await?, None);
    publish(&document, 3).await?;
    assert_eq!((document.read().await?, memory.list(&Path::default()).await?), (Some(BTreeSet::from([3])), vec![Path::from(OWN)]));
    Ok(())
}

#[tokio::test]
async fn a_revision_asks_for_no_document_beside_it_and_writes_only_what_is_new() -> Result<(), StateFailure> {
    let requests = async |beside: usize| {
        let (memory, point, key) = (Memory::default(), Failpoint::off(), key()?);
        let [environment, counted] = [memory.clone(), memory.behind(&point)].map(|store| Partition { key: Some(Arc::clone(&key)), ..over(store) });
        for name in 0..beside {
            publish(&environment.document(&name.to_string()), 1).await?;
        }
        let document = counted.document("last");
        publish(&document, 1).await?;
        let first = point.calls();
        publish(&document, 1).await?;
        let repeated = point.calls() - first;
        publish(&document, 2).await?;
        Ok::<_, StateFailure>([first, repeated, point.calls() - first - repeated])
    };
    let [first, ..] = requests(1).await?;
    assert_eq!(requests(20).await?, [first, 1, 2], "the first revision, one read, then one read and one write");
    Ok(())
}

#[tokio::test]
async fn partitions_and_documents_are_listed_apart() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    environment.child("runs").claim::<String, u8>(Scope::everything(), &holder("ann")).await?.release().await?;
    let names = ["head", "head~", "theme/dark"];
    for name in names {
        publish(&environment.document(name), 1).await?;
    }
    assert_eq!(environment.children().await?.into_values().map(|child| child.root).collect::<Vec<_>>(), [environment.child("runs").root]);
    let documents = environment.documents::<BTreeSet<u8>>().await?;
    assert_eq!(documents.keys().map(String::as_str).collect::<Vec<_>>(), names);
    for (name, document) in documents {
        assert_eq!(document.read().await?, Some(BTreeSet::from([1])), "{name}");
    }
    Ok(())
}

// --- [CHANGES]

#[tokio::test(start_paused = true)]
async fn a_watcher_is_told_each_new_value_once_and_goes_on_after_a_failed_question() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let document = over(memory.clone()).document("published");
    let watched = over(memory.behind(&Fault::LostReply.at(1))).document::<BTreeSet<u8>>("published");
    let mut changes = pin!(watched.changes(INTERVAL));
    let mut told = async || timeout(INTERVAL * 5, changes.next()).await.ok().flatten().transpose();
    assert_eq!(told().await?, Some(None), "nobody has published");
    assert_matches!(told().await, Err(StateFailure::Store(_)));
    let published: [(&[u8], Option<&[u8]>); 6] = [(&[], None), (&[1], Some(&[1])), (&[1], None), (&[2], Some(&[1, 2])), (&[3, 4], Some(&[1, 2, 3, 4])), (&[], None)];
    for (ids, expected) in published {
        for id in ids {
            publish(&document, *id).await?;
        }
        assert_eq!(told().await?, expected.map(|expected| Some(expected.iter().copied().collect())), "published {ids:?}");
    }
    Ok(())
}
