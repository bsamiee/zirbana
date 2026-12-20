use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::SystemTime;

use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_document::host::paths::{Directory, EngineHome, Location};

use super::{Process, engine};

fn tended(home: &Path) -> io::Result<Output> { Process::captured(engine(home).arg("tend")) }

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| entry.map(|found| found.path())).collect() }

#[test]
fn tend_keeps_reachable_roots_and_recent_staging_files_when_docker_is_down() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let (standing, deleted) = (home.path().join("standing"), home.path().join("deleted"));
    let directory = EngineHome::User(home.path());
    let roots = directory.path(Location::Directory(Directory::Roots));
    fs_err::create_dir_all(&roots)?;
    fs_err::create_dir_all(&standing)?;
    let (old, writing) = (roots.join(".tmp-old"), roots.join(".tmp-current"));
    let unrelated = roots.join("directory");
    let (live, gone) = (directory.path(Location::Root { root: &standing }), directory.path(Location::Root { root: &deleted }));
    [(&live, &standing), (&gone, &deleted), (&old, &standing), (&writing, &deleted)].into_iter().try_for_each(|(file, root)| fs_err::write(file, root.as_os_str().as_encoded_bytes()))?;
    [&old, &live].into_iter().try_for_each(|path| fs_err::OpenOptions::new().write(true).open(path)?.set_modified(SystemTime::UNIX_EPOCH))?;
    fs_err::create_dir(&unrelated)?;
    fs_err::write(unrelated.join("owned-elsewhere"), b"outside the root records")?;
    let output = tended(home.path())?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()),
        (Ok(ExitCode::Ok), b"".as_slice(), b"".as_slice()),
        "the local sweep completes with its private Docker socket absent"
    );
    assert_eq!(listed(&roots)?, BTreeSet::from([live.clone(), writing.clone(), unrelated.clone()]), "old reachable roots, recent staging, and unmanaged directories survive");
    assert_eq!(fs_err::read(live)?, standing.as_os_str().as_encoded_bytes(), "the reachable record's content");
    assert_eq!(fs_err::read(writing)?, deleted.as_os_str().as_encoded_bytes(), "a recent unpublished record stays intact");
    assert_eq!(fs_err::read(unrelated.join("owned-elsewhere"))?, b"outside the root records");
    Ok(())
}

#[test]
fn tend_leaves_sweep_work_to_the_lock_holder_then_reclaims_it_after_release() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let directory = EngineHome::User(home.path());
    let absent = home.path().join("absent");
    let record = directory.path(Location::Root { root: &absent });
    fs_err::create_dir_all(record.parent().ok_or(ErrorKind::NotFound)?)?;
    fs_err::write(&record, absent.as_os_str().as_encoded_bytes())?;
    let lock = fs_err::File::create(directory.path(Location::MaintenanceLock))?;
    lock.lock()?;
    let skipped = tended(home.path())?;
    assert_eq!(
        (ExitCode::try_from(skipped.status), skipped.stderr.as_slice(), fs_err::read(&record)?),
        (Ok(ExitCode::Ok), b"".as_slice(), absent.as_os_str().as_encoded_bytes().to_vec()),
        "the held lock leaves the record intact"
    );
    lock.unlock()?;
    let swept = tended(home.path())?;
    assert_eq!(
        (ExitCode::try_from(swept.status), swept.stderr.as_slice(), listed(record.parent().ok_or(ErrorKind::NotFound)?)?),
        (Ok(ExitCode::Ok), b"".as_slice(), BTreeSet::new()),
        "the same record is stale once the lock is available"
    );
    Ok(())
}

#[test]
fn a_user_sweep_requires_a_home_and_reports_the_missing_argument() -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let output = Process::captured(engine(home.path()).arg("tend").env_remove("HOME"))?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()),
        (Ok(ExitCode::Usage), b"".as_slice(), b"error: the user operation requires a home directory through `HOME` or `--home`\n".as_slice())
    );
    assert_eq!(listed(home.path())?, BTreeSet::new(), "the command touched none of the supplied working directory");
    Ok(())
}

#[cfg(target_os = "macos")]
mod launchd;
