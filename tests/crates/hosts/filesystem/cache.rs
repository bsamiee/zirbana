use core::error::Error;
use core::sync::atomic::{AtomicU8, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::future::join_all;
use jiff::Timestamp;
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
use zirbana_filesystem::cache::{Entry, prune};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Step {
    Read { owner: &'static str, purpose: &'static str, key: &'static str, is_failing: bool },
    ComeOrGo(&'static str),
    Prune,
}

fn step() -> impl Strategy<Value = Step> {
    let owner = || select(vec!["ann", "ben"]);
    let read = (owner(), select(vec!["image", "schema"]), select(vec!["one", "two", "three"]), weighted(0.2));
    prop_oneof![
        5 => read.prop_map(|(owner, purpose, key, is_failing)| Step::Read { owner, purpose, key, is_failing }),
        2 => owner().prop_map(Step::ComeOrGo),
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
                    let fresh = (!is_failing).then(|| format!("{key} of turn {turn}").into_bytes()).ok_or(ErrorKind::QuotaExceeded);
                    let want = stored.get(key).cloned().map_or_else(|| fresh.clone(), Ok);
                    let got = Cache::new(at("answers"), at(owner)).get_or_insert(key, purpose, async || fresh.map_err(io::Error::from)).await;
                    prop_assert_eq!(got.map_err(|failure| failure.kind()), want.clone(), "{:?} of turn {}", step, turn);
                    if let Ok(held) = want {
                        stored.insert(key, held);
                        needed.insert((owner, purpose), key);
                    }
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
    for polls in 0.. {
        let (key, productions) = (polls.to_string(), AtomicU8::new(0));
        let read = async |caller: usize| {
            let cache = Cache::new(folder.path().join("answers"), folder.path().join(caller.to_string()));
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
    let reading = async {
        for turn in 0..200_u32 {
            let passing = turn.to_string();
            for (owner, want) in [("steady", "0"), (passing.as_str(), passing.as_str())] {
                let place = folder.path().join(owner);
                fs_err::create_dir_all(&place)?;
                let got = Cache::new(answers.clone(), place).get_or_insert(owner, "image", async || Ok::<_, io::Error>(turn.to_string().into_bytes())).await?;
                assert_eq!(got, want.as_bytes(), "{owner} at turn {turn}");
            }
            fs_err::remove_dir(folder.path().join(passing))?;
        }
        Ok(())
    };
    let pruning = async {
        loop {
            Cache::prune(answers.clone()).await?;
        }
    };
    tokio::select! {
        read = reading => read,
        ended = pruning => ended,
    }
}

#[tokio::test]
async fn a_purpose_of_any_name_ends_with_its_folder() -> io::Result<()> {
    let folder = TempDir::new()?;
    let [answers, owner] = ["answers", "checkout"].map(|name| folder.path().join(name));
    fs_err::create_dir(&owner)?;
    let read = Cache::new(answers.clone(), owner.clone()).get_or_insert("key", "owner", async || Ok::<_, io::Error>(b"answer".to_vec())).await?;
    let removed = Cache::prune(answers.clone()).await?;
    fs_err::remove_dir(owner)?;
    assert_eq!((read.as_slice(), removed, Cache::prune(answers).await?), (b"answer".as_slice(), 0, 1));
    Ok(())
}

#[tokio::test]
async fn a_folder_loses_what_is_orphaned_or_older_than_the_limit_and_nothing_else() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let [earlier, oldest] = [Timestamp::from_second(999)?, Timestamp::from_second(1_000)?];
    for (class, modified) in [("orphaned", oldest), ("aged", earlier), ("aging", oldest), ("needed", earlier), ("unreadable", earlier)] {
        let [file, nested] = ["file", "folder"].map(|kind| folder.path().join(class).with_extension(kind));
        fs_err::write(&file, class)?;
        fs_err::create_dir(&nested)?;
        fs_err::write(nested.join("child"), class)?;
        [file, nested].iter().try_for_each(|path| fs_err::File::open(path)?.set_modified(modified.into()))?;
    }
    let classify = |path: &Path, _| match path.file_stem().and_then(OsStr::to_str) {
        Some("orphaned") => Ok(Some(Entry::Orphaned)),
        Some("aged" | "aging") => Ok(Some(Entry::Aging)),
        Some("needed") => Ok(None),
        _ => Err(io::Error::from(ErrorKind::PermissionDenied)),
    };
    let (removed, failures) = prune(folder.path().to_owned(), oldest, classify).await?;
    let left = fs_err::read_dir(folder.path())?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<BTreeSet<_>>>()?;
    let want = ["aging.file", "aging.folder", "needed.file", "needed.folder", "unreadable.file", "unreadable.folder"].map(OsString::from);
    assert_eq!((removed, failures.len(), left), (4, 2, want.into()));
    Ok(())
}
