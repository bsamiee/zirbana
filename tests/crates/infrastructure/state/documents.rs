use core::assert_matches;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt, Stream, StreamExt};
use object_store::{Error, UpdateVersion, path::Path};
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_faults::{Failpoint, Fault, Schedule, SweepError, block_on_paused, preempt_after, sweep};
use zirbana_state::{Document, Files, Scope, StateFailure, Store, store::Stored};
use zirbana_state_tests::{Memory, holder, over};

use crate::model::notifies;

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("a store that lets this program write {own}")]
struct Restricted {
    memory: Memory,
    own: Path,
}

impl Restricted {
    fn admit(&self, key: &Path) -> object_store::Result<()> { (*key == self.own).ok_or_else(|| Error::PermissionDenied { path: key.to_string(), source: "the credential does not reach it".into() }) }
}

#[async_trait]
impl Store for Restricted {
    async fn read(&self, key: &Path) -> object_store::Result<Option<Stored>> { self.memory.read(key).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> object_store::Result<Option<UpdateVersion>> {
        self.admit(key)?;
        self.memory.write(key, at, bytes).await
    }

    async fn list(&self, prefix: &Path) -> object_store::Result<Vec<Path>> { self.memory.list(prefix).await }

    async fn remove(&self, key: &Path) -> object_store::Result<()> {
        self.admit(key)?;
        self.memory.remove(key).await
    }
}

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
fn a_revision_whose_reply_is_lost_counts_once_beside_another_writer(schedule: Schedule, #[strategy = 0_usize..12] call: usize) {
    let memory = Memory::default();
    let [interrupted, other] = [memory.behind(&Fault::LostReply.at(call)), memory].map(|store| over(store).document::<Vec<usize>>("published"));
    let append =
        async |document: &Document<Vec<usize>>, writer: usize| document.revise(|published| Ok::<_, StateFailure>((published.unwrap_or_default().into_iter().chain([writer]).collect(), ()))).await;
    let (answers, published) = block_on_paused(async {
        let answers = schedule.run([append(&interrupted, 0).boxed_local(), append(&other, 1).boxed_local()]).await;
        Ok::<_, StateFailure>((answers, other.read().await?.unwrap_or_default()))
    })??;
    let counts = [0, 1].map(|writer| published.iter().filter(|entry| **entry == writer).count());
    let is_counted_once = answers.iter().zip(counts).all(|(answer, count)| count == 1 || answer.is_err() && count == 0);
    prop_assert_eq!((is_counted_once, counts.iter().sum::<usize>()), (true, published.len()), "{:?} after {:?}", published, answers);
}

#[tokio::test]
async fn a_program_publishes_with_access_to_its_own_document_alone() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let own = over(memory.clone()).root.join("published");
    let document = over(Restricted { memory: memory.clone(), own: own.clone() }).document("published");
    publish(&document, 1).await?;
    publish(&document, 2).await?;
    assert_eq!((document.read().await?, memory.list(&Path::default()).await?), (Some(BTreeSet::from([1, 2])), vec![own]));
    Ok(())
}

#[tokio::test]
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

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_acknowledged_revision_survives_a_lost_reply(#[values(Fault::LostRequest, Fault::LostReply, Fault::Cancellation)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let [interrupted, recovered] = [memory.behind(point), memory].map(|store| over(store).document("published"));
        let mut acknowledged = BTreeSet::new();
        for id in 1..=3 {
            acknowledged.extend(point.run(publish(&interrupted, id)).await.and_then(Result::ok).map(|()| id));
        }
        let published = recovered.read().await?.unwrap_or_default();
        assert!(acknowledged.is_subset(&published), "{point} acknowledged {acknowledged:?} and kept {published:?}");
        publish(&recovered, 4).await?;
        assert_eq!(recovered.read().await?.unwrap_or_default(), &published | &BTreeSet::from([4]), "{point}");
        Ok(())
    })
    .await
    .map(drop)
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
    assert_eq!(document.read().await?, None);
    Ok(())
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
