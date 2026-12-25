#![cfg_attr(feature = "downloads", feature(once_cell_try))]

use std::io::{self, ErrorKind};

#[cfg(feature = "digests")]
use digest_io::HashWriter;
#[cfg(feature = "digests")]
use sha2::Sha256;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
pub mod cache;
#[cfg(feature = "downloads")]
pub mod downloads;
pub mod locks;
pub mod replacement;

#[cfg(feature = "cache")]
pub use cache::Cache;
#[cfg(feature = "downloads")]
pub use downloads::{Download, DownloadError};
pub use locks::Lock;
pub use replacement::replace;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn existing<T>(held: io::Result<T>) -> io::Result<Option<T>> {
    match held {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        held => held.map(Some),
    }
}

#[cfg(feature = "digests")]
pub fn digest(source: impl io::Read) -> io::Result<[u8; 32]> {
    let mut hash = HashWriter::<Sha256, _>::new(io::sink());
    io::copy(&mut io::BufReader::with_capacity(1 << 18, source), &mut hash)?;
    Ok(hash.finalize().into())
}

#[cfg(feature = "async-locks")]
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { tokio::task::spawn_blocking(work).await? }
