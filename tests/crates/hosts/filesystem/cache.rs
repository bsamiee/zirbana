use core::sync::atomic::{AtomicU8, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future::join_all;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::sample::select;
use proptest::strategy::{Just, Strategy};
use proptest::test_runner::{Config, TestCaseError};
use proptest::{prop_assert_eq, prop_oneof, property_test};
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::task::yield_now;
use zirbana_faults::abandoned;
use zirbana_filesystem::Cache;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Step {
    Read { owner: &'static str, purpose: &'static str, key: &'static str, is_failing: bool },
    Retain(&'static str, Vec<&'static str>),
    ComeOrGo(&'static str),
    Prune,
}

fn step() -> impl Strategy<Value = Step> {
    let (owners, purposes) = (|| select(vec!["ann", "ben"]), || select(vec!["image", "../owner", ""]));
    let read = (owners(), purposes(), select(vec!["one", "a/b", ".."]), weighted(0.2));
    prop_oneof![
        5 => read.prop_map(|(owner, purpose, key, is_failing)| Step::Read { owner, purpose, key, is_failing }),
        1 => (owners(), vec(purposes(), 0..3)).prop_map(|(owner, stated)| Step::Retain(owner, stated)),
        2 => owners().prop_map(Step::ComeOrGo),
        2 => Just(Step::Prune),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(128))]
fn an_entry_is_produced_once_and_stands_until_no_folder_there_needs_it(#[strategy = vec(step(), 1..24)] steps: Vec<Step>) {
    let folder = TempDir::new()?;
    let at = |name: &str| folder.path().join(name);
    let (mut stored, mut needed, mut present) = (BTreeMap::<&str, Vec<u8>>::new(), BTreeMap::<(&str, &str), &str>::new(), BTreeSet::<&str>::new());
    Builder::new_current_thread().enable_all().build()?.block_on(async {
        for (turn, step) in steps.into_iter().enumerate() {
            match step {
                Step::Read { owner, purpose, key, is_failing } => {
                    let fresh = if is_failing { Err(ErrorKind::QuotaExceeded) } else { Ok(turn.to_string().into_bytes()) };
                    let want = stored.get(key).cloned().map_or_else(|| fresh.clone(), Ok);
                    let got = Cache::new(at("answers"), at(owner)).get_or_insert(key, purpose, async || fresh.map_err(io::Error::from)).await;
                    prop_assert_eq!(got.map_err(|failure| failure.kind()), want.clone(), "`{}` at turn {}", key, turn);
                    if let Ok(held) = want {
                        stored.insert(key, held);
                        needed.insert((owner, purpose), key);
                    }
                }
                Step::Retain(owner, stated) => {
                    Cache::new(at("answers"), at(owner)).retain(&stated).await?;
                    needed.retain(|(who, purpose), _| *who != owner || stated.contains(purpose));
                }
                Step::ComeOrGo(owner) if present.remove(owner) => fs_err::remove_dir(at(owner))?,
                Step::ComeOrGo(owner) => {
                    present.insert(owner);
                    fs_err::create_dir(at(owner))?;
                }
                Step::Prune => {
                    let before = stored.len();
                    needed.retain(|(owner, _), _| present.contains(owner));
                    stored.retain(|key, _| needed.values().any(|kept| kept == key));
                    prop_assert_eq!(Cache::prune(at("answers")).await?, before - stored.len(), "entries removed at turn {}", turn);
                }
            }
        }
        Ok::<_, TestCaseError>(())
    })?;
}

#[tokio::test]
async fn callers_of_one_key_share_one_production_whenever_another_caller_leaves() -> io::Result<()> {
    let folder = TempDir::new()?;
    let cache = Cache::new(folder.path().join("answers"), folder.path().to_owned());
    for polls in 0.. {
        let (key, productions) = (polls.to_string(), AtomicU8::new(0));
        let read = async |_| {
            let produce = async || {
                yield_now().await;
                Ok::<_, io::Error>(vec![productions.fetch_add(1, Ordering::Relaxed)])
            };
            cache.get_or_insert(&key, "image", produce).await
        };
        let (left, answers) = tokio::join!(abandoned(polls, read(0)), join_all((1..6).map(&read)));
        assert_eq!(answers.into_iter().collect::<io::Result<BTreeSet<_>>>()?, BTreeSet::from([vec![0]]), "a caller left after {polls} polls");
        if left.transpose()?.is_some() {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_entry_a_folder_needs_outlives_the_prunes_beside_its_reads() -> io::Result<()> {
    let folder = TempDir::new()?;
    let answers = folder.path().join("answers");
    let cache = Cache::new(answers.clone(), folder.path().to_owned());
    let read = async |key: &str, purpose: &str, fresh: u32| cache.get_or_insert(key, purpose, async || Ok::<_, io::Error>(fresh.to_string().into_bytes())).await;
    let reading = async {
        for turn in 0..200 {
            let key = format!("turn {turn}");
            let got = [read("steady", "schema", turn).await?, read(&key, "image", turn).await?, read(&key, "image", turn + 1).await?];
            assert_eq!(got, [0, turn, turn].map(|produced| produced.to_string().into_bytes()));
        }
        Ok(())
    };
    let pruning = async {
        loop {
            Cache::prune(answers.clone()).await?;
        }
    };
    tokio::select! {
        done = reading => done,
        ended = pruning => ended,
    }
}
