use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana::literal;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;

use super::{Process, engine};

fn tended(home: &Path) -> io::Result<Output> { Process::captured(engine(home).arg("prune")) }

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| entry.map(|found| found.path())).collect() }

#[test]
fn prune_keeps_the_record_of_a_deleted_checkout_until_docker_answers() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let deleted = home.path().join("deleted");
    let folder = EngineHome::User(home.path()).path(Location::CheckoutFolder { project: &checkout(&literal!(Name, "tools"), &deleted).name });
    fs_err::create_dir_all(folder.with_file_name(""))?;
    fs_err::write(&folder, deleted.as_os_str().as_encoded_bytes())?;
    let output = tended(home.path())?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice(), b"".as_slice()));
    assert!(fs_err::exists(&folder)?, "its containers may still run");
    Ok(())
}

#[test]
fn prune_leaves_the_sweep_to_the_lock_holder_and_finishes_it_after_release() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let engines = EngineHome::User(home.path()).path(Location::Directory(Directory::Engine));
    fs_err::create_dir_all(engines.join("1.4.2"))?;
    let lock = fs_err::File::create(EngineHome::User(home.path()).path(Location::MaintenanceLock))?;
    lock.lock()?;
    let skipped = tended(home.path())?;
    assert_eq!((ExitCode::try_from(skipped.status), skipped.stderr.as_slice(), listed(&engines)?.len()), (Ok(ExitCode::Ok), b"".as_slice(), 1), "the held lock keeps the unused engine");
    lock.unlock()?;
    let swept = tended(home.path())?;
    assert_eq!((ExitCode::try_from(swept.status), swept.stderr.as_slice(), listed(&engines)?.len()), (Ok(ExitCode::Ok), b"".as_slice(), 0), "the released lock lets the sweep finish");
    Ok(())
}

#[cfg(target_os = "macos")]
mod launchd;
