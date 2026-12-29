#[cfg(feature = "async-locks")]
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
#[cfg(feature = "async-locks")]
use std::path::PathBuf;

#[cfg(feature = "async-locks")]
use backon::{ExponentialBuilder, Retryable};
use rustix::fs::{FlockOperation, flock};
use rustix::io::retry_on_intr;

#[cfg(feature = "async-locks")]
use crate::blocking;
use crate::{existing, replacement::prepare_parent};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Shared,
    Exclusive,
}

impl Access {
    const fn blocking(self) -> FlockOperation {
        match self {
            Self::Shared => FlockOperation::LockShared,
            Self::Exclusive => FlockOperation::LockExclusive,
        }
    }

    const fn nonblocking(self) -> FlockOperation {
        match self {
            Self::Shared => FlockOperation::NonBlockingLockShared,
            Self::Exclusive => FlockOperation::NonBlockingLockExclusive,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Free,
    Exists,
    ExistsAndFree,
}

#[derive(Debug)]
pub struct Lock {
    file: fs_err::File,
}

impl Lock {
    fn new(path: &Path, open: fn(&Path) -> io::Result<fs_err::File>, operation: FlockOperation) -> io::Result<Self> {
        loop {
            let lock = Self { file: open(path)? };
            retry_on_intr(|| flock(&lock.file, operation)).map_err(|source| io::Error::new(source.kind(), format!("could not lock `{}`: {source}", path.display())))?;
            if lock.file.metadata()?.nlink() > 0 {
                break Ok(lock);
            }
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path { self.file.path() }

    pub fn is_held(path: &Path) -> io::Result<bool> { free(existing(Self::new(path, open, Access::Shared.nonblocking()))).map(|lock| lock.is_none()) }

    pub fn acquire(path: &Path, access: Access) -> io::Result<Self> { Self::new(path, create, access.blocking()) }

    pub fn acquire_if(path: &Path, access: Access, condition: Condition) -> io::Result<Option<Self>> {
        match condition {
            Condition::Free => free(Self::new(path, create, access.nonblocking())),
            Condition::Exists => existing(Self::new(path, open, access.blocking())),
            Condition::ExistsAndFree => free(existing(Self::new(path, open, access.nonblocking()))).map(Option::flatten),
        }
    }

    #[cfg(feature = "async-locks")]
    pub async fn acquire_async(path: impl Into<PathBuf>, access: Access) -> io::Result<Self> { wait(path.into(), create, access).await }

    #[cfg(feature = "async-locks")]
    pub async fn acquire_if_async(path: impl Into<PathBuf>, access: Access, condition: Condition) -> io::Result<Option<Self>> {
        let path = path.into();
        match condition {
            Condition::Exists => existing(wait(path, open, access).await),
            Condition::Free | Condition::ExistsAndFree => blocking(move || Self::acquire_if(&path, access, condition)).await,
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) { drop(self.file.unlock()); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn open(path: &Path) -> io::Result<fs_err::File> { fs_err::File::open(path) }

fn create(path: &Path) -> io::Result<fs_err::File> { fs_err::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(prepare_parent(path)?) }

fn free<T>(attempt: io::Result<T>) -> io::Result<Option<T>> {
    match attempt {
        Err(taken) if taken.kind() == ErrorKind::WouldBlock => Ok(None),
        attempt => attempt.map(Some),
    }
}

#[cfg(feature = "async-locks")]
async fn wait(path: PathBuf, open: fn(&Path) -> io::Result<fs_err::File>, access: Access) -> io::Result<Lock> {
    let attempt = || {
        let path = path.clone();
        blocking(move || Lock::new(&path, open, access.nonblocking()))
    };
    let backoff = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().with_jitter();
    attempt.retry(backoff).when(|taken| taken.kind() == ErrorKind::WouldBlock).await
}
