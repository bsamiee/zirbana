#![feature(deref_patterns, error_reporter, impl_trait_in_assoc_type, nonpoison_mutex, sync_nonpoison)]

use std::io;
use std::path::PathBuf;

use tokio::task;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn locked(lock: PathBuf) -> Result<fs_err::File, DriverError> {
    let held = task::spawn_blocking(move || -> io::Result<fs_err::File> {
        lock.parent().map(fs_err::create_dir_all).transpose()?;
        let file = fs_err::File::create(lock)?;
        file.lock()?;
        Ok(file)
    });
    Ok(held.await.map_err(io::Error::from)??)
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

pub use error::{Call, DriverError, Unbuilt, Unended, Unforwarded, Unready};
