use std::{collections::BTreeMap, io, process::Command};

use futures::future::{MaybeDone, join_all, maybe_done};
use proptest::prelude::{ProptestConfig, prop};
use proptest::property_test;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::time::{Duration, timeout};
use zirbana_filesystem::locks::{Access, Lock};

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
                assert_eq!((Lock::try_acquire(&path, access)?.is_some(), is_blocked), (available, false), "{access:?} with {held:?}");
            }
            assert_eq!((Lock::is_held(&path)?, held.len() < 2 || !has_writer), (has_writer, true), "{held:?}");
        }
        Ok::<_, io::Error>(())
    };
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    crate::observe(|| runtime.block_on(acquire()), || Command::new("true").status().map(drop))?;
}
