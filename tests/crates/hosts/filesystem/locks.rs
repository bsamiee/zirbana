use core::iter;
use core::sync::atomic::{AtomicBool, Ordering};
use std::process::Command;
use std::{io, thread};

use tempfile::TempDir;
use zirbana_filesystem::locks::{Access, Lock};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn shared_holders_exclude_a_writer_until_the_last_one_leaves() -> io::Result<()> {
    let folder = TempDir::new()?;
    let file = folder.path().join("state/plan.lock");
    let readers = [Lock::acquire(&file, Access::Shared)?, Lock::acquire(&file, Access::Shared)?];
    assert!(Lock::try_acquire(&file, Access::Exclusive)?.is_none());
    drop(readers);
    let writer = Lock::try_acquire(&file, Access::Exclusive)?;
    assert!(writer.is_some() && Lock::is_held(&file)?);
    drop(writer);
    assert!(!Lock::is_held(&file)?);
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
