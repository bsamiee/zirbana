use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::{select, subsequence};
use tempfile::TempDir;
use zirbana_faults::ran;
use zirbana_filesystem::Cache;

// --- [TYPES] ---------------------------------------------------------------------------

const CHECKOUTS: [&str; 2] = ["first", "second"];
const PURPOSES: [&str; 2] = ["shop", "mail"];

#[derive(Debug, Clone)]
enum Step {
    Read { checkout: &'static str, purpose: &'static str, key: &'static str },
    Retain { checkout: &'static str, purposes: Vec<&'static str> },
    Leave(&'static str),
    Prune,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let checkout = || select(CHECKOUTS.to_vec());
    let read = (checkout(), select(PURPOSES.to_vec()), select(vec!["old", "new"])).prop_map(|(checkout, purpose, key)| Step::Read { checkout, purpose, key });
    let retain = (checkout(), subsequence(PURPOSES.to_vec(), 0..=2)).prop_map(|(checkout, purposes)| Step::Retain { checkout, purposes });
    proptest::collection::vec(prop_oneof![4 => read, 2 => retain, 1 => checkout().prop_map(Step::Leave), 2 => Just(Step::Prune)], 1..16)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_answer_stays_while_a_checkout_needs_it_for_a_stated_purpose(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let folder = TempDir::new()?;
        let answers = folder.path().join("answers");
        let (mut present, mut stored, mut needed) = (BTreeSet::new(), BTreeSet::new(), BTreeMap::new());
        for step in &steps {
            match step {
                Step::Read { checkout, purpose, key } => {
                    fs_err::create_dir_all(folder.path().join(checkout))?;
                    present.insert(*checkout);
                    let mut is_produced = false;
                    let produce = async || {
                        is_produced = true;
                        Ok::<_, io::Error>(key.as_bytes().to_vec())
                    };
                    assert_eq!(Cache::new(answers.clone(), folder.path().join(checkout)).get_or_insert(key, purpose, produce).await?, key.as_bytes());
                    assert_eq!(is_produced, stored.insert(*key), "{step:?}");
                    needed.insert((*checkout, *purpose), *key);
                }
                Step::Retain { checkout, purposes } => {
                    Cache::new(answers.clone(), folder.path().join(checkout)).retain(purposes).await?;
                    needed.retain(|(owner, purpose), _| owner != checkout || purposes.contains(purpose));
                }
                Step::Leave(checkout) if present.remove(checkout) => fs_err::remove_dir(folder.path().join(checkout))?,
                Step::Leave(_) => (),
                Step::Prune => {
                    needed.retain(|(owner, _), _| present.contains(owner));
                    let left = needed.values().copied().collect::<BTreeSet<_>>();
                    assert_eq!(Cache::prune(answers.clone()).await?, stored.difference(&left).count(), "{step:?}");
                    stored = left;
                }
            }
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn one_answer_is_produced_once_for_all_who_ask_and_a_failure_is_not_kept() -> io::Result<()> {
    let folder = TempDir::new()?;
    let caches = CHECKOUTS.map(|checkout| Cache::new(folder.path().join("answers"), folder.path().join(checkout)));
    let [cache, other] = &caches;
    let runs = AtomicUsize::new(0);
    let read = async |held: &Cache, key| {
        let produce = async || {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<_, io::Error>(format!("answer {}", runs.fetch_add(1, Ordering::Relaxed)).into_bytes())
        };
        held.get_or_insert(key, "purpose", produce).await
    };
    let (first, second) = tokio::join!(read(cache, "closure"), read(other, "closure"));
    assert_eq!((first?, second?), (b"answer 0".to_vec(), b"answer 0".to_vec()));
    assert_eq!(fs_err::read_dir(folder.path().join("answers.locks"))?.count(), 0, "a stored answer needs no lock");
    let failed = cache.get_or_insert("broken", "purpose", async || Err::<Vec<u8>, _>(io::Error::other("the producer failed"))).await;
    assert_eq!(failed.map_err(|failure| failure.to_string()), Err("the producer failed".to_owned()));
    assert_eq!(read(cache, "broken").await?, b"answer 1", "a failure is not kept");
    Ok(())
}
