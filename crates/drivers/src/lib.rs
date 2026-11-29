#![feature(deref_patterns, error_reporter, impl_trait_in_assoc_type, nonpoison_mutex, sync_nonpoison)]

use std::fs::TryLockError;
use std::io;
use std::path::{Path, PathBuf};

use tokio::task;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn locked(lock: PathBuf, take: fn(&fs_err::File) -> io::Result<()>) -> Result<fs_err::File, DriverError> {
    let held = task::spawn_blocking(move || -> io::Result<fs_err::File> {
        let file = opened(&lock)?;
        take(&file)?;
        Ok(file)
    });
    Ok(held.await.map_err(io::Error::from)??)
}

pub fn tried(lock: &Path, take: fn(&fs_err::File) -> Result<(), TryLockError>) -> Result<Option<fs_err::File>, DriverError> {
    let file = opened(lock)?;
    match take(&file) {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(source)) => Err(source.into()),
    }
}

fn opened(lock: &Path) -> io::Result<fs_err::File> {
    lock.parent().map(fs_err::create_dir_all).transpose()?;
    fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(lock)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod docker;
mod error;
mod fetch;
pub mod git;
pub mod machine;
pub mod registry;
pub mod secrets;
pub mod share;
pub mod ssh;
pub mod supervisor;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use error::{At, Call, DriverError, Unbuilt, Unended, Unforwarded, Unready};
