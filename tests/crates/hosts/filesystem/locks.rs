use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use core::sync::atomic::{AtomicBool, Ordering};
use std::process::Command;
use std::{io, thread};

use futures::FutureExt;
use futures::future::{LocalBoxFuture, join_all};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::test_runner::{Config, TestCaseError};
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana_filesystem::locks::{Access, Lock};

// --- [FIXTURES] ------------------------------------------------------------------------

fn admits(holders: &[Access], access: Access) -> bool {
    match access {
        Access::Shared => !holders.contains(&Access::Exclusive),
        Access::Exclusive => holders.is_empty(),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(96))]
fn a_lock_is_held_by_one_writer_or_by_readers_and_by_nobody_who_left(
    #[strategy = vec((0..4_usize, option::of(select(vec![Access::Shared, Access::Exclusive]))), 1..24)] steps: Vec<(usize, Option<Access>)>,
) {
    Builder::new_current_thread().enable_all().start_paused(true).build()?.block_on(async {
        let folder = TempDir::new()?;
        let path = folder.path().join("state/plan.lock");
        let mut holding = BTreeMap::<usize, (Access, Lock)>::new();
        let mut waiting = BTreeMap::<usize, (Access, LocalBoxFuture<'_, io::Result<Lock>>)>::new();
        let holders = |held: &BTreeMap<usize, (Access, Lock)>| held.values().map(|(access, _)| *access).collect::<Vec<_>>();
        for (caller, wanted) in steps {
            drop((holding.remove(&caller), waiting.remove(&caller)));
            match wanted {
                Some(access) if admits(&holders(&holding), access) => drop(holding.insert(caller, (access, Lock::acquire(&path, access)?))),
                Some(access) => drop(waiting.insert(caller, (access, Lock::acquire_async(path.clone(), access).boxed_local()))),
                None => (),
            }
            let settled = join_all(waiting.iter_mut().map(async |(waiter, (access, lock))| (*waiter, *access, timeout(Duration::from_secs(1), lock).await))).await;
            for (waiter, access, granted) in settled {
                if let Ok(lock) = granted {
                    waiting.remove(&waiter);
                    holding.insert(waiter, (access, lock?));
                }
            }
            let held = holders(&holding);
            prop_assert!(held.len() < 2 || !held.contains(&Access::Exclusive), "{held:?} hold it at once");
            prop_assert!(!waiting.values().any(|(access, _)| admits(&held, *access)), "a waiter is left out beside {held:?}");
            prop_assert_eq!(Lock::is_held(&path)?, !held.is_empty(), "{:?}", held);
            for access in [Access::Shared, Access::Exclusive] {
                prop_assert_eq!(Lock::try_acquire(&path, access)?.is_some(), admits(&held, access), "{:?} beside {:?}", access, held);
            }
        }
        Ok::<_, TestCaseError>(())
    })?;
}

#[test]
fn waiters_beyond_the_blocking_threads_leave_these_to_other_work() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let path = folder.path().join("plan.lock");
    let runtime = Builder::new_current_thread().enable_all().max_blocking_threads(2).build()?;
    let _held = Lock::acquire(&path, Access::Exclusive)?;
    let worked = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = join_all(iter::repeat_with(|| Lock::acquire_async(path.clone(), Access::Shared)).take(8)) => Ok(Ok(None)),
            worked = timeout(Duration::from_secs(5), async { spawn_blocking(|| "done").await.map(Some) }) => worked,
        }
    })??;
    assert_eq!(worked, Some("done"));
    Ok(())
}

#[test]
fn a_lock_given_back_is_free_while_other_threads_start_programs() -> io::Result<()> {
    let folder = TempDir::new()?;
    let file = folder.path().join("lock");
    let done = AtomicBool::new(false);
    let start = || {
        while !done.load(Ordering::Relaxed) {
            Command::new("true").status()?;
        }
        Ok::<_, io::Error>(())
    };
    thread::scope(|scope| {
        let starting = [(); 4].map(|()| scope.spawn(start));
        let refused = iter::repeat_with(|| Lock::try_acquire(&file, Access::Exclusive).map(|held| held.is_none())).take(2_000).collect::<io::Result<Vec<_>>>();
        done.store(true, Ordering::Relaxed);
        starting.into_iter().try_for_each(|started| started.join().map_err(|_| io::Error::other("a thread panicked"))?)?;
        assert!(!refused?.contains(&true), "a program inherits the file until it runs, and the lock with it");
        Ok(())
    })
}
