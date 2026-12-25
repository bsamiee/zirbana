use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future::join_all;
use proptest::prelude::{Strategy, prop, prop_oneof};
use proptest::property_test;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use tokio::time::{Duration, timeout};
use zirbana_faults::{abandoned, ran};
use zirbana_filesystem::Cache;

use crate::replacement::watched;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Step {
    Read(&'static str, bool),
    Retain,
    Go,
    Prune,
}

fn step() -> impl Strategy<Value = (&'static str, &'static str, Step)> {
    let read = (prop::sample::select(vec!["one", "a/b", ".."]), prop::bool::weighted(0.2)).prop_map(|(key, is_failing)| Step::Read(key, is_failing));
    let step = prop_oneof![5 => read, 5 => prop::sample::select(vec![Step::Retain, Step::Go, Step::Prune])];
    (prop::sample::select(vec!["ann", "ben"]), prop::sample::select(vec!["image", "../owner", ""]), step)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_entry_stands_until_no_folder_there_needs_it(#[strategy = prop::collection::vec(step(), 1..24)] steps: Vec<(&'static str, &'static str, Step)>) {
    let folder = TempDir::new()?;
    let at = |name: &str| folder.path().join(name);
    let (mut stored, mut needed) = (BTreeMap::<&str, Vec<u8>>::new(), BTreeMap::<(&str, &str), &str>::new());
    ran(async {
        for (turn, (owner, purpose, step)) in steps.into_iter().enumerate() {
            let cache = Cache::new(at("answers"), at(owner));
            match step {
                Step::Read(key, is_failing) => {
                    fs_err::create_dir_all(at(owner))?;
                    let fresh = if is_failing { Err(ErrorKind::QuotaExceeded) } else { Ok(turn.to_string().into_bytes()) };
                    let want = stored.get(key).cloned().map_or_else(|| fresh.clone(), Ok);
                    let got = cache.get_or_insert(key, purpose, async || fresh.map_err(io::Error::from)).await;
                    assert_eq!(got.map_err(|failure| failure.kind()), want, "`{key}` at turn {turn}");
                    if let Ok(held) = want {
                        stored.insert(key, held);
                        needed.insert((owner, purpose), key);
                    }
                }
                Step::Retain => {
                    cache.retain([purpose]).await?;
                    needed.retain(|(who, kept), _| *who != owner || *kept == purpose);
                }
                Step::Go => drop(fs_err::remove_dir(at(owner))),
                Step::Prune => {
                    let before = stored.len();
                    needed.retain(|(who, _), _| fs_err::exists(at(who)).is_ok_and(|is_there| is_there));
                    stored.retain(|key, _| needed.values().any(|kept| kept == key));
                    assert_eq!(Cache::prune(at("answers")).await?, before - stored.len(), "entries removed at turn {turn}");
                }
            }
        }
        Ok(())
    })?;
}

#[test]
fn callers_share_one_production_that_outlives_who_leaves_and_the_prunes_beside_it() -> io::Result<()> {
    let (folder, runs) = (TempDir::new()?, AtomicUsize::new(0));
    let cache = Cache::new(folder.path().join("answers"), folder.path().to_owned());
    let read = async |key: usize| {
        let produce = async || spawn_blocking(|| ()).await.map(|()| runs.fetch_add(1, Ordering::Relaxed).to_string().into_bytes()).map_err(io::Error::from);
        cache.get_or_insert(&key.to_string(), "image", produce).await
    };
    let calling = async {
        for polls in 0.. {
            let (left, stayed) = tokio::join!(abandoned(polls, read(polls)), join_all([polls; 5].map(&read)));
            let got = stayed.into_iter().collect::<io::Result<BTreeSet<_>>>()?;
            assert_eq!((got.len(), runs.load(Ordering::Relaxed)), (1, polls + 1), "a caller left after {polls} polls");
            if left.transpose()?.is_some() {
                break;
            }
        }
        Ok::<_, io::Error>(())
    };
    let reading = async || {
        for key in 1_000..1_400 {
            assert_eq!(read(key).await?, read(key).await?, "an entry the folder needs is produced again");
        }
        Ok::<_, io::Error>(())
    };
    let runtime = Builder::new_current_thread().enable_all().max_blocking_threads(2).build()?;
    runtime.block_on(async { timeout(Duration::from_secs(10), Box::pin(calling)).await })??;
    watched(|| runtime.block_on(reading()), || runtime.block_on(Cache::prune(folder.path().join("answers"))).map(drop))?
}
