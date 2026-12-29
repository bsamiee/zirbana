#![feature(default_field_values)]
#![cfg_attr(feature = "downloads", feature(once_cell_try))]

use std::io::{self, ErrorKind};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
mod cache;
#[cfg(feature = "downloads")]
mod downloads;
pub mod locks;
mod ownership;
pub mod replacement;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "async-locks")]
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { tokio::task::spawn_blocking(work).await? }

pub fn existing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        result => result.map(Some),
    }
}

#[cfg(feature = "digests")]
pub fn digest(source: impl io::Read) -> io::Result<[u8; 32]> {
    let mut hash = digest_io::HashWriter::<sha2::Sha256, _>::new(io::sink());
    io::copy(&mut io::BufReader::with_capacity(1 << 18, source), &mut hash)?;
    Ok(hash.finalize().into())
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
pub use cache::Cache;
#[cfg(feature = "downloads")]
pub use downloads::{Artifact, Download, DownloadError};
pub use ownership::Owner;
pub use replacement::replace;
