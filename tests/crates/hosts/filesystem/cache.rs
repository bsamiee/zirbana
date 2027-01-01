use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::{channel::oneshot, future::join_all};
use proptest::prelude::{Strategy, prop, prop_oneof};
use proptest::property_test;
use tempfile::TempDir;
use tokio::time::{Duration, timeout};
use tokio::{runtime::Builder, task::spawn_blocking};
use zirbana_faults::{block_on, cancel_after};
use zirbana_filesystem::Cache;

use crate::folder_in_memory;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Step {
    Read(&'static str, bool),
    Retain,
    RemoveOwner,
    Prune,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn step() -> impl Strategy<Value = (&'static str, &'static str, Step)> {
    let read = (prop::sample::select(vec!["one", "a/b", ".."]), prop::bool::weighted(0.2)).prop_map(|(key, is_failing)| Step::Read(key, is_failing));
    let step = prop_oneof![read, prop::sample::select(vec![Step::Retain, Step::RemoveOwner, Step::Prune])];
    (prop::sample::select(vec!["ann", "ben"]), prop::sample::select(vec!["image", "../owner", ""]), step)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn pruning_keeps_entries_referenced_by_existing_owners(#[strategy = prop::collection::vec(step(), 1..24)] steps: Vec<(&'static str, &'static str, Step)>) {
    let folder = folder_in_memory()?;
    let at = |name: &str| folder.path().join(name);
    let (mut stored, mut references) = (BTreeMap::<&str, Vec<u8>>::new(), BTreeMap::<(&str, &str), &str>::new());
    block_on(async {
        for (turn, (owner, purpose, step)) in steps.into_iter().enumerate() {
            let cache = Cache::new(at("answers"), at(owner));
            match step {
                Step::Read(key, is_failing) => {
                    fs_err::create_dir_all(at(owner))?;
                    let fresh = (!is_failing).then(|| turn.to_string().into_bytes()).ok_or(ErrorKind::QuotaExceeded);
                    let want = stored.get(key).cloned().map_or_else(|| fresh.clone(), Ok);
                    let got = cache.get_or_insert(key, purpose, async || fresh.map_err(io::Error::from)).await;
                    assert_eq!(got.map_err(|failure| failure.kind()), want, "`{key}` at turn {turn}");
                    if let Ok(bytes) = want {
                        stored.insert(key, bytes);
                        references.insert((owner, purpose), key);
                    }
                }
                Step::Retain => {
                    cache.retain([purpose]).await?;
                    references.retain(|(directory, kept), _| *directory != owner || *kept == purpose);
                }
                Step::RemoveOwner => drop(fs_err::remove_dir(at(owner))),
                Step::Prune => {
                    let before = stored.len();
                    references.retain(|(directory, _), _| fs_err::exists(at(directory)).unwrap_or(false));
                    stored.retain(|key, _| references.values().any(|kept| kept == key));
                    assert_eq!(Cache::prune(at("answers")).await?, before - stored.len(), "entries removed at turn {turn}");
                }
            }
        }
        Ok(())
    })?;
}

#[test]
fn concurrent_reads_share_one_producer_during_cancellation_and_pruning() -> io::Result<()> {
    let (folder, runs) = (folder_in_memory()?, AtomicUsize::new(0));
    let cache = Cache::new(folder.path().join("answers"), folder.path().to_owned());
    let read = async |key: usize| {
        let produce = async || spawn_blocking(|| ()).await.map(|()| runs.fetch_add(1, Ordering::Relaxed).to_string().into_bytes()).map_err(io::Error::from);
        cache.get_or_insert(&key.to_string(), "image", produce).await
    };
    let concurrent_reads = async {
        for polls in 0.. {
            let (cancelled, readers) = tokio::join!(cancel_after(polls, read(polls)), join_all([polls; 5].map(&read)));
            let values = readers.into_iter().collect::<io::Result<BTreeSet<_>>>()?;
            assert_eq!((values.len(), runs.load(Ordering::Relaxed)), (1, polls + 1), "reader cancelled after {polls} polls");
            if cancelled.transpose()?.is_some() {
                break;
            }
        }
        Ok::<_, io::Error>(())
    };
    let repeated_reads = async || {
        for key in 1_000..1_400 {
            assert_eq!(read(key).await?, read(key).await?, "pruning evicted referenced entry {key}");
        }
        Ok::<_, io::Error>(())
    };
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(2).build()?;
    runtime.block_on(async { timeout(Duration::from_secs(10), Box::pin(concurrent_reads)).await })??;
    crate::observe(|| runtime.block_on(repeated_reads()), || runtime.block_on(Cache::prune(folder.path().join("answers"))).map(drop))
}

#[test]
fn a_waiting_reader_produces_the_entry_once_the_first_producer_failed() -> io::Result<()> {
    let folder = TempDir::new()?;
    let cache = Cache::new(folder.path().join("answers"), folder.path().to_owned());
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    runtime.block_on(async {
        let (fail, failing) = oneshot::channel::<()>();
        let refuse = async || {
            let (Ok(()) | Err(oneshot::Canceled)) = failing.await;
            Err::<Vec<u8>, _>(io::Error::from(ErrorKind::QuotaExceeded))
        };
        let mut first = pin!(cache.get_or_insert("answer", "image", refuse));
        let mut second = pin!(cache.get_or_insert("answer", "other", async || Ok::<_, io::Error>(b"second".to_vec())));
        assert_matches!(timeout(Duration::from_secs(1), &mut first).await, Err(_), "the first producer runs");
        assert_matches!(timeout(Duration::from_secs(1), &mut second).await, Err(_), "the second reader waits for it");
        drop(fail);
        let (first, second) = tokio::join!(first, second);
        assert_eq!((first.map_err(|failure| failure.kind()), second?), (Err(ErrorKind::QuotaExceeded), b"second".to_vec()));
        assert_eq!(fs_err::read_dir(folder.path().join("answers.locks"))?.count(), 0, "lock files beside a stored entry");
        Ok(())
    })
}
