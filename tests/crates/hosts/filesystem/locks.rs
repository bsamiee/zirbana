use core::error::Error;
use core::iter;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Command;
use std::{io, thread};

use futures::FutureExt;
use futures::future::{LocalBoxFuture, join_all};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::test_runner::{Config, TestCaseError};
use proptest::{option, prop_assert_eq, property_test};
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_filesystem::locks::{Access, Lock};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCESSES: [Access; 2] = [Access::Shared, Access::Exclusive];

fn admits(holders: &[Access], access: Access) -> bool { holders.is_empty() || (access == Access::Shared && !holders.contains(&Access::Exclusive)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(96))]
fn a_lock_has_one_writer_or_readers_and_is_free_once_they_left_while_programs_start(#[strategy = vec((0..4_usize, option::of(select(ACCESSES.to_vec()))), 1..24)] steps: Vec<(usize, Option<Access>)>) {
    let (folder, is_done) = (TempDir::new()?, AtomicBool::new(false));
    let path = folder.path().join("state/plan.lock");
    let following = async {
        let mut holding = BTreeMap::<usize, (Access, Lock)>::new();
        let mut waiting = BTreeMap::<usize, (Access, LocalBoxFuture<'_, io::Result<Lock>>)>::new();
        for (caller, wanted) in steps {
            drop((holding.remove(&caller), waiting.remove(&caller)));
            waiting.extend(wanted.map(|access| (caller, (access, Lock::acquire_async(path.clone(), access).boxed_local()))));
            let settled = join_all(waiting.iter_mut().map(async |(waiter, (access, lock))| (*waiter, *access, timeout(Duration::from_secs(1), lock).await))).await;
            for (waiter, access, granted) in settled {
                if let Ok(lock) = granted {
                    waiting.remove(&waiter);
                    holding.insert(waiter, (access, lock?));
                }
            }
            let held = holding.values().map(|(access, _)| *access).collect::<Vec<_>>();
            let is_exclusive = held.len() < 2 || !held.contains(&Access::Exclusive);
            let left_out = waiting.values().filter(|(access, _)| admits(&held, *access)).count();
            let free = ACCESSES.map(|access| Lock::try_acquire(&path, access).map(|lock| lock.is_some()));
            let [shared, exclusive] = free;
            prop_assert_eq!((is_exclusive, left_out, Lock::is_held(&path)?), (true, 0, !held.is_empty()), "{:?}", held);
            prop_assert_eq!([shared?, exclusive?], ACCESSES.map(|access| admits(&held, access)), "beside {:?}", held);
        }
        Ok::<_, TestCaseError>(())
    };
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !is_done.load(Ordering::Relaxed) {
                    drop(Command::new("true").status());
                }
            });
        }
        let followed = runtime.block_on(following);
        is_done.store(true, Ordering::Relaxed);
        followed
    })?;
}

#[test]
fn waiters_beyond_the_blocking_threads_leave_these_to_other_work() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let path = folder.path().join("plan.lock");
    let _held = Lock::acquire(&path, Access::Exclusive)?;
    let worked = Builder::new_current_thread().enable_all().max_blocking_threads(2).build()?.block_on(async {
        tokio::select! {
            biased;
            _ = join_all(iter::repeat_with(|| Lock::acquire_async(path.clone(), Access::Shared)).take(8)) => None,
            worked = timeout(Duration::from_secs(5), async { spawn_blocking(|| "done").await }) => worked.ok(),
        }
    });
    assert_eq!(worked.transpose()?, Some("done"));
    Ok(())
}
