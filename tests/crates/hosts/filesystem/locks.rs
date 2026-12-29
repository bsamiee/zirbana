use std::{collections::BTreeMap, io, process::Command};

use futures::future::{MaybeDone, join_all, maybe_done};
use proptest::prelude::{ProptestConfig, prop};
use proptest::property_test;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::time::{Duration, timeout};
use zirbana_filesystem::locks::{Access, Condition, Lock};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(48))]
fn locks_allow_one_writer_or_shared_readers_while_processes_start(
    #[strategy = prop::collection::vec((0..4_usize, prop::sample::select(vec![None, Some(Access::Shared), Some(Access::Exclusive)])), 1..24)] steps: Vec<(usize, Option<Access>)>,
) {
    let folder = TempDir::new()?;
    let path = folder.path().join("state/plan.lock");
    let acquire = async || {
        let mut callers = BTreeMap::<usize, (Access, MaybeDone<_>)>::new();
        for (caller, wanted) in &steps {
            callers.remove(caller);
            callers.extend(wanted.map(|access| (*caller, (access, maybe_done(Box::pin(Lock::acquire_async(path.clone(), access)))))));
            join_all(callers.values_mut().map(|(_, lock)| timeout(Duration::from_secs(1), lock))).await;
            let (done, waiting) = callers.values().partition::<Vec<_>, _>(|(_, lock)| matches!(lock, MaybeDone::Done(_)));
            let held = done.iter().map(|(access, _)| *access).collect::<Vec<_>>();
            let has_writer = held.contains(&Access::Exclusive);
            for (access, available) in [(Access::Shared, !has_writer), (Access::Exclusive, held.is_empty())] {
                let is_blocked = available && waiting.iter().any(|(requested, _)| *requested == access);
                assert_eq!((Lock::acquire_if(&path, access, Condition::Free)?.is_some(), is_blocked), (available, false), "{access:?} with {held:?}");
            }
            assert_eq!((Lock::is_held(&path)?, held.len() < 2 || !has_writer), (has_writer, true), "{held:?}");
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
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    runtime.block_on(async {
        assert!(Lock::acquire_if_async(folder.as_path(), Access::Exclusive, Condition::Exists).await?.is_none(), "nothing is there to lock");
        assert!(!fs_err::exists(&folder)?, "an attempt on a missing folder created it");
        fs_err::create_dir(&folder)?;
        let worker = Lock::acquire_if_async(folder.as_path(), Access::Exclusive, Condition::ExistsAndFree).await?.ok_or(io::ErrorKind::WouldBlock)?;
        assert!(Lock::acquire_if_async(folder.as_path(), Access::Shared, Condition::ExistsAndFree).await?.is_none(), "two hold {}", worker.path().display());
        let removing = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            fs_err::remove_dir(worker.path())?;
            drop(worker);
            Ok::<_, io::Error>(())
        };
        let (waited, removed) = tokio::join!(Lock::acquire_if_async(folder.as_path(), Access::Exclusive, Condition::Exists), removing);
        removed?;
        assert!(waited?.is_none(), "the lock outlived the folder it was for");
        Ok(())
    })
}
