use std::io;
use std::os::unix::fs::PermissionsExt;

use tempfile::TempDir;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{replace, replacement};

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
fn a_replacement_appears_whole_with_its_mode_and_an_abandoned_one_never_does() -> io::Result<()> {
    let folder = TempDir::new()?;
    let file = folder.path().join("keys/app.key");
    replace(&file, 0o600, b"first".as_slice())?;
    let mut reader = fs_err::File::open(&file)?;
    let mut abandoned = replacement::stage(&file, 0o600)?;
    io::Write::write_all(&mut abandoned, b"half")?;
    drop(abandoned);
    assert_eq!(fs_err::read(&file)?, b"first");
    replace(&file, 0o640, b"second".as_slice())?;
    assert_eq!((io::read_to_string(&mut reader)?.as_str(), fs_err::read(&file)?.as_slice()), ("first", b"second".as_slice()), "a reader keeps the file it opened");
    assert_eq!(fs_err::metadata(&file)?.permissions().mode() & 0o777, 0o640);
    assert_eq!(fs_err::read_dir(folder.path().join("keys"))?.count(), 1, "no staged file stays");
    Ok(())
}
