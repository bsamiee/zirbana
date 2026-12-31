use core::pin::{Pin, pin};
use core::{assert_matches, iter, time::Duration};
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::{FutureExt, Stream, StreamExt};
use object_store::{Error, path::Path};
use proptest::{prelude::prop_assert_eq, property_test, sample::select};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_faults::{Failpoint, Fault, Schedule, SweepError, block_on_paused, preempt_after, sweep};
use zirbana_state::{Document, Files, Partition, Scope, StateFailure, Store};
use zirbana_state_tests::{Access, Memory, holder, over};

use crate::model::notifies;
use crate::{key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: Duration = Duration::from_secs(5);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn publish(document: &Document<BTreeSet<u8>>, id: u8) -> Result<(), StateFailure> { document.revise(|published| Ok((published.unwrap_or_default().into_iter().chain([id]).collect(), ()))).await }

async fn changed(changes: &mut Pin<&mut impl Stream<Item = Result<(), StateFailure>>>) -> Result<bool, StateFailure> {
    timeout(INTERVAL * 10, changes.next()).await.ok().flatten().transpose().map(|change| change.is_some())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REVISIONS]

#[property_test]
fn concurrent_revisions_each_build_on_the_one_before(schedule: Schedule) {
    let document = over(Memory::default()).document::<Vec<usize>>("published");
    let revise = async |writer: usize| {
        let appended = document.revise(|published: Option<Vec<usize>>| {
            let published = published.unwrap_or_default();
            let place = published.len();
            Ok::<_, StateFailure>(([published, vec![writer]].concat(), place))
        });
        appended.await
    };
    let (places, published) = block_on_paused(async {
        let places = schedule.run((0..4).map(|writer| revise(writer).boxed_local())).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok::<_, StateFailure>((places, document.read().await?.unwrap_or_default()))
    })??;
    let found = places.iter().map(|&place| published.get(place).copied()).collect::<Vec<_>>();
    prop_assert_eq!((found, published.len()), ((0..4).map(Some).collect(), 4), "{:?} at {:?}", published, places);
}

#[property_test]
fn a_revision_counts_once_beside_another_writer_whatever_is_lost(
    schedule: Schedule,
    #[strategy = 0_usize..12] call: usize,
    #[strategy = select(vec![Fault::LostRequest, Fault::LostReply, Fault::Cancellation])] fault: Fault,
) {
    let (memory, point) = (Memory::default(), fault.at(call));
    let [interrupted, other] = [memory.behind(&point), memory].map(|store| over(store).document::<Vec<usize>>("published"));
    let append =
        async |document: &Document<Vec<usize>>, writer: usize| document.revise(|published| Ok::<_, StateFailure>((published.unwrap_or_default().into_iter().chain([writer]).collect(), ()))).await;
    let (answers, published) = block_on_paused(async {
        let first = async { point.run(append(&interrupted, 0)).await.is_some_and(|answer| answer.is_ok()) };
        let second = async { append(&other, 1).await.is_ok() };
        let answers = schedule.run([first.boxed_local(), second.boxed_local()]).await;
        append(&other, 2).await?;
        Ok::<_, StateFailure>((answers, other.read().await?.unwrap_or_default()))
    })??;
    let counts = [0, 1, 2].map(|writer| published.iter().filter(|entry| **entry == writer).count());
    let is_counted_once = iter::zip(answers.iter().chain([&true]), counts).all(|(is_acknowledged, count)| count == 1 || !is_acknowledged && count == 0);
    prop_assert_eq!((is_counted_once, counts.iter().sum::<usize>()), (true, published.len()), "{:?} after {:?}", published, answers);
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
    publish(&document, 2).await?;
    assert_eq!(document.read().await?, Some(BTreeSet::from([1, 2])));
    assert_matches!(point.run(over(memory.behind(&point)).document::<BTreeSet<u8>>("published").remove()).await, None, "it dies before it deletes");
    assert_eq!(document.read().await?, None);
    publish(&document, 3).await?;
    assert_eq!((document.read().await?, memory.list(&Path::default()).await?), (Some(BTreeSet::from([3])), vec![Path::from(OWN)]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_removal_never_takes_a_later_value_along() -> Result<(), StateFailure> {
    for polls in 0.. {
        let document = over(Memory::default()).document::<BTreeSet<u8>>("published");
        publish(&document, 1).await?;
        let beginning = document.revise(|published| {
            let begins_anew = published.is_none();
            Ok::<_, StateFailure>((published.unwrap_or_default().into_iter().chain([2]).collect(), begins_anew))
        });
        let (removed, begins_anew, is_removed_first) = preempt_after(polls, document.remove(), beginning).await;
        removed?;
        assert_eq!(document.read().await?, begins_anew?.then(|| BTreeSet::from([2])), "after {polls} polls");
        if is_removed_first {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_revision_that_changes_nothing_writes_nothing() -> Result<(), StateFailure> {
    let point = Failpoint::off();
    let document = over(Memory::default().behind(&point)).document("published");
    publish(&document, 1).await?;
    let requests = async |id: u8| {
        let before = point.calls();
        publish(&document, id).await.map(|()| point.calls() - before)
    };
    assert_eq!((requests(1).await?, requests(2).await?), (1, 2), "one read, then one read and one write");
    document.remove().await?;
    document.remove().await?;
    assert_eq!(document.read().await?, None);
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_removed_document_leaves_the_store_also_after_an_interruption(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let [interrupted, partition] = [memory.behind(point), memory].map(over);
        let document = partition.document::<BTreeSet<u8>>("published");
        publish(&document, 1).await?;
        let answer = point.run(interrupted.document::<BTreeSet<u8>>("published").remove()).await;
        sleep(partition.lease * 2).await;
        let left = document.read().await?;
        assert!(left.is_none() || !matches!(answer, Some(Ok(()))), "{point} left {left:?} after {answer:?}");
        for named in partition.documents::<BTreeSet<u8>>().await?.values() {
            named.remove().await?;
        }
        assert_eq!(object_count(&partition).await?, 0, "{point} after the next removal");
        publish(&document, 2).await?;
        assert_eq!(document.read().await?, Some(BTreeSet::from([2])), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_first_revision_survives_the_cleanup_of_a_claim_around_it() -> Result<(), StateFailure> {
    for polls in 0.. {
        let partition = over(Memory::default());
        let document = partition.document("published");
        let claiming = async { partition.claim::<String, String>(Scope::everything(), &holder("ann")).await?.release().await };
        let (published, released, is_published_first) = preempt_after(polls, publish(&document, 1), claiming).await;
        released?;
        published?;
        assert_eq!(document.read().await?, Some(BTreeSet::from([1])), "after {polls} polls");
        if is_published_first {
            break;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_document_is_dated_by_the_clock_of_its_store() -> Result<(), StateFailure> {
    let partition = over(Memory::default());
    let document = partition.document("published");
    publish(&document, 1).await?;
    let earlier = partition.time().await?;
    sleep(INTERVAL).await;
    publish(&document, 2).await?;
    let dated = document.read_dated().await?.map(|(at, published)| (at.duration_since(earlier).unsigned_abs(), published));
    assert_eq!(dated, Some((INTERVAL, BTreeSet::from([1, 2]))));
    Ok(())
}

// --- [NEIGHBOURS]

#[tokio::test]
async fn a_first_revision_reads_no_document_beside_it() -> Result<(), StateFailure> {
    let requests = async |beside: usize| {
        let (memory, point) = (Memory::default(), Failpoint::off());
        let partition = Partition { key: Some(key()?), ..over(memory.clone()) };
        for page in 0..beside {
            partition.document(&page.to_string()).revise(|_| Ok::<_, StateFailure>((page, ()))).await?;
        }
        let last = Partition { store: Arc::new(memory.behind(&point)), ..partition }.document("last");
        last.revise(|_| Ok::<_, StateFailure>((beside, ()))).await?;
        Ok::<_, StateFailure>(point.calls())
    };
    assert_eq!(requests(20).await?, requests(1).await?);
    Ok(())
}

#[tokio::test]
async fn partitions_and_documents_are_listed_apart() -> Result<(), StateFailure> {
    let partition = over(Memory::default());
    partition.child("runs").claim::<String, u8>(Scope::everything(), &holder("ann")).await?.release().await?;
    let names = ["head", "head~", "theme/dark"];
    for name in names {
        publish(&partition.document(name), 1).await?;
    }
    assert_eq!(partition.stored().await?, BTreeSet::from([partition.child("runs").root]));
    let documents = partition.documents::<BTreeSet<u8>>().await?;
    assert_eq!(documents.keys().map(String::as_str).collect::<Vec<_>>(), names);
    for (name, document) in documents {
        assert_eq!(document.read().await?, Some(BTreeSet::from([1])), "{name}");
    }
    Ok(())
}

// --- [CHANGES]

#[tokio::test(start_paused = true)]
async fn a_watcher_hears_of_each_new_version_once() -> Result<(), StateFailure> {
    let document = over(Memory::default()).document("published");
    let mut changes = pin!(document.changes(INTERVAL));
    assert!(changed(&mut changes).await?, "the version it starts from, here none");
    assert!(!changed(&mut changes).await?, "nobody published");
    for (id, is_new) in [(1, true), (1, false), (2, true)] {
        publish(&document, id).await?;
        assert_eq!(changed(&mut changes).await?, is_new, "published {id}");
    }
    publish(&document, 3).await?;
    publish(&document, 4).await?;
    assert_eq!((changed(&mut changes).await?, changed(&mut changes).await?), (true, false), "two versions between two questions");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_watcher_goes_on_after_a_failed_question() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let document = over(memory.clone()).document("published");
    let watched = over(memory.behind(&Fault::LostReply.at(1))).document::<BTreeSet<u8>>("published");
    let mut changes = pin!(watched.changes(INTERVAL));
    assert!(changed(&mut changes).await?);
    publish(&document, 1).await?;
    assert_matches!(changed(&mut changes).await, Err(StateFailure::Store(_)));
    assert!(changed(&mut changes).await?, "the version it could not ask for");
    Ok(())
}

#[tokio::test]
async fn local_files_tell_a_watcher_at_once() -> Result<(), Box<dyn core::error::Error>> {
    let folder = TempDir::new()?;
    Ok(notifies(&over(Files::new(folder.path().to_owned()))).await?)
}
