use std::io;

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
