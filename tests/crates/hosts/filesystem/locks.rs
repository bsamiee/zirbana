use std::collections::BTreeMap;
use std::io;
use std::process::Command;

use futures::future::{MaybeDone, join_all, maybe_done};
use proptest::prelude::{ProptestConfig, prop};
use proptest::property_test;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::time::{Duration, timeout};
use zirbana_filesystem::locks::{Access, Lock};

use crate::replacement::watched;

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig::with_cases(48))]
fn a_lock_has_one_writer_or_readers_and_is_free_once_they_left_while_programs_start(
    #[strategy = prop::collection::vec((0..4_usize, prop::sample::select(vec![None, Some(Access::Shared), Some(Access::Exclusive)])), 1..24)] steps: Vec<(usize, Option<Access>)>,
) {
    let folder = TempDir::new()?;
    let path = folder.path().join("state/plan.lock");
    let following = async || {
        let mut callers = BTreeMap::<usize, (Access, MaybeDone<_>)>::new();
        for (caller, wanted) in &steps {
            callers.remove(caller);
            callers.extend(wanted.map(|access| (*caller, (access, maybe_done(Box::pin(Lock::acquire_async(path.clone(), access)))))));
            join_all(callers.values_mut().map(|(_, lock)| timeout(Duration::from_secs(1), lock))).await;
            let (done, waiting) = callers.values().partition::<Vec<_>, _>(|(_, lock)| matches!(lock, MaybeDone::Done(_)));
            let held = done.iter().map(|(access, _)| *access).collect::<Vec<_>>();
            for (access, is_open) in [(Access::Shared, !held.contains(&Access::Exclusive)), (Access::Exclusive, held.is_empty())] {
                let is_left_out = is_open && waiting.iter().any(|(waited, _)| *waited == access);
                assert_eq!((Lock::try_acquire(&path, access)?.is_some(), is_left_out), (is_open, false), "{access:?} beside {held:?}");
            }
            let is_written = held.contains(&Access::Exclusive);
            assert_eq!((Lock::is_held(&path)?, held.len() < 2 || !is_written), (is_written, true), "{held:?}");
        }
        Ok::<_, io::Error>(())
    };
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build()?;
    watched(|| runtime.block_on(following()), || Command::new("true").status().map(drop))??;
}
