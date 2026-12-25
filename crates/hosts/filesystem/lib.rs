#![cfg_attr(feature = "downloads", feature(once_cell_try))]

#[cfg(feature = "digests")]
use std::io::BufRead;
use std::io::{self, ErrorKind};

#[cfg(feature = "digests")]
use sha2::{Digest, Sha256};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "cache")]
pub mod cache;
pub mod directories;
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
    let (mut source, mut hash) = (io::BufReader::with_capacity(1 << 18, source), Sha256::new());
    while let read @ [_, ..] = source.fill_buf()? {
        hash.update(read);
        let count = read.len();
        source.consume(count);
    }
    Ok(hash.finalize().into())
}

#[cfg(feature = "async-locks")]
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { tokio::task::spawn_blocking(work).await? }
