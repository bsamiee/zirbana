#![feature(default_field_values)]
#![cfg_attr(feature = "downloads", feature(once_cell_try))]

use std::io::{self, ErrorKind};
#[cfg(feature = "tokio")]
use std::{
    fs::Metadata,
    path::{Path, PathBuf},
};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
mod cache;
#[cfg(feature = "downloads")]
mod downloads;
pub mod locks;
mod ownership;
pub mod replacement;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn existing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        result => result.map(Some),
    }
}

#[cfg(feature = "tokio")]
pub async fn entries(folder: PathBuf) -> io::Result<Vec<(PathBuf, Metadata)>> { blocking(move || list(&folder)).await }

#[cfg(feature = "digests")]
pub fn digest(source: impl io::Read) -> io::Result<[u8; 32]> {
    let mut hash = digest_io::HashWriter::<sha2::Sha256, _>::new(io::sink());
    io::copy(&mut io::BufReader::with_capacity(1 << 18, source), &mut hash)?;
    Ok(hash.finalize().into())
}

#[cfg(feature = "tokio")]
fn list(folder: &Path) -> io::Result<Vec<(PathBuf, Metadata)>> {
    let entries = existing(fs_err::read_dir(folder))?.into_iter().flatten();
    entries.filter_map(|entry| existing(entry.and_then(|entry| entry.metadata().map(|metadata| (entry.path(), metadata)))).transpose()).collect()
}

#[cfg(feature = "tokio")]
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { tokio::task::spawn_blocking(work).await? }

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
pub use cache::Cache;
#[cfg(feature = "downloads")]
pub use downloads::{Artifact, Download, DownloadError, fetch};
pub use ownership::{Owner, Ownership};
pub use replacement::replace;
