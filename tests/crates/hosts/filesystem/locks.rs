use std::{collections::BTreeMap, io, process::Command};
#[cfg(target_os = "linux")]
use std::{process, thread};

use futures::future::{MaybeDone, join_all, maybe_done};
use proptest::prelude::{ProptestConfig, prop};
use proptest::property_test;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::time::{Duration, timeout};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, LockFile};

use crate::folder_in_memory;

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(48))]
fn locks_allow_one_writer_or_shared_readers_while_processes_start(
    #[strategy = prop::collection::vec((0..4_usize, prop::sample::select(vec![None, Some(Access::Shared), Some(Access::Exclusive)])), 1..24)] steps: Vec<(usize, Option<Access>)>,
) {
    let folder = folder_in_memory()?;
    let file = LockFile::new(folder.path().join("state/plan.lock"));
    let acquire = async || {
        let mut callers = BTreeMap::<usize, (Access, MaybeDone<_>)>::new();
        for (caller, wanted) in &steps {
            callers.remove(caller);
            callers.extend(wanted.map(|access| (*caller, (access, maybe_done(Box::pin(file.clone().lock_async(access)))))));
            join_all(callers.values_mut().map(|(_, lock)| timeout(Duration::from_secs(1), lock))).await;
            let (done, waiting) = callers.values().partition::<Vec<_>, _>(|(_, lock)| matches!(lock, MaybeDone::Done(_)));
            let held = done.iter().map(|(access, _)| *access).collect::<Vec<_>>();
            let has_writer = held.contains(&Access::Exclusive);
            for (access, available) in [(Access::Shared, !has_writer), (Access::Exclusive, held.is_empty())] {
                let is_blocked = available && waiting.iter().any(|(requested, _)| *requested == access);
                assert_eq!((file.try_lock(access)?.is_some(), is_blocked), (available, false), "{access:?} with {held:?}");
            }
            assert_eq!((file.is_locked()?, held.len() < 2 || !has_writer), (has_writer, true), "{held:?}");
        }
        Ok::<_, io::Error>(())
    };
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    crate::observe(|| runtime.block_on(acquire()), || Command::new("true").status().map(drop))?;
}

#[test]
fn a_lock_on_an_existing_folder_ends_with_the_folder() -> io::Result<()> {
    let root = TempDir::new()?;
    let folder = root.path().join("attempt");
    let file = LockFile::existing(&folder);
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    runtime.block_on(async {
        assert!(existing(file.clone().lock_async(Access::Exclusive).await)?.is_none(), "nothing is there to lock");
        assert!(!fs_err::exists(&folder)?, "an attempt on a missing folder created it");
        fs_err::create_dir(&folder)?;
        let worker = file.try_lock(Access::Exclusive)?.ok_or(io::ErrorKind::WouldBlock)?;
        assert!(file.try_lock(Access::Shared)?.is_none(), "two hold {}", worker.path().display());
        let removing = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            fs_err::remove_dir(worker.path())?;
            drop(worker);
            Ok::<_, io::Error>(())
        };
        let (waited, removed) = tokio::join!(file.clone().lock_async(Access::Exclusive), removing);
        removed?;
        assert!(existing(waited)?.is_none(), "the lock outlived the folder it was for");
        Ok(())
    })
}

#[cfg(target_os = "linux")]
#[test]
fn a_waiting_caller_locks_the_file_that_took_the_place_of_a_removed_one() -> io::Result<()> {
    let folder = TempDir::new()?;
    let path = folder.path().join("plan.lock");
    let file = LockFile::new(&path);
    let removed = file.lock(Access::Exclusive)?;
    let caller = format!(" {} ", process::id());
    let is_waiting = || fs_err::read_to_string("/proc/locks").map(|locks| locks.lines().any(|lock| lock.contains("->") && lock.contains(&caller)));
    thread::scope(|scope| {
        let waiting = scope.spawn(|| file.lock(Access::Exclusive));
        while !is_waiting()? {
            thread::yield_now();
        }
        fs_err::remove_file(&path)?;
        drop(removed);
        let _held = waiting.join().map_err(|_| io::Error::other("the waiting caller panicked"))??;
        assert!(file.try_lock(Access::Exclusive)?.is_none(), "two hold {}", path.display());
        Ok(())
    })
}
