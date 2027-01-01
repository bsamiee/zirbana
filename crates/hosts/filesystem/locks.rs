#[cfg(feature = "tokio")]
use core::time::Duration;
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[cfg(feature = "tokio")]
use backon::{ExponentialBuilder, Retryable};

#[cfg(feature = "tokio")]
use crate::blocking;
use crate::{existing, replacement::prepare_parent};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Shared,
    Exclusive,
}

#[derive(Debug, Clone)]
pub struct LockFile {
    path: PathBuf,
    open: fn(&Path, Access) -> io::Result<fs_err::File>,
}

impl LockFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), open: |path, _| fs_err::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(prepare_parent(path)?) }
    }

    pub fn existing(path: impl Into<PathBuf>) -> Self {
        let open = |path: &Path, access: Access| match access {
            Access::Shared => fs_err::File::open(path),
            Access::Exclusive => fs_err::OpenOptions::new().read(true).write(true).open(path).or_else(|_| fs_err::File::open(path)),
        };
        Self { path: path.into(), open }
    }

    pub fn is_locked(&self) -> io::Result<bool> { existing(Self::existing(&self.path).try_lock(Access::Shared)).map(|lock| matches!(lock, Some(None))) }

    pub fn try_lock(&self, access: Access) -> io::Result<Option<Lock>> {
        let locked = self.acquire(access, |file| match access {
            Access::Shared => Ok(file.try_lock_shared()?),
            Access::Exclusive => Ok(file.try_lock()?),
        });
        match locked {
            Err(taken) if taken.kind() == ErrorKind::WouldBlock => Ok(None),
            locked => locked.map(Some),
        }
    }

    pub fn lock(&self, access: Access) -> io::Result<Lock> {
        self.acquire(access, |file| match access {
            Access::Shared => file.lock_shared(),
            Access::Exclusive => file.lock(),
        })
    }

    #[cfg(feature = "tokio")]
    pub async fn lock_async(self, access: Access) -> io::Result<Lock> {
        let attempt = || {
            let file = self.clone();
            blocking(move || file.try_lock(access)?.ok_or_else(|| ErrorKind::WouldBlock.into()))
        };
        let backoff = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().with_jitter();
        attempt.retry(backoff).when(|taken| taken.kind() == ErrorKind::WouldBlock).await
    }

    fn acquire(&self, access: Access, flock: impl Fn(&File) -> io::Result<()>) -> io::Result<Lock> {
        let identity = |metadata: Metadata| (metadata.dev(), metadata.ino());
        loop {
            let lock = Lock { file: (self.open)(&self.path, access)? };
            let locked = flock(lock.file.file()).and_then(|()| {
                let current = existing(fs_err::metadata(&self.path))?.map(identity);
                Ok(current == Some(identity(lock.file.metadata()?)))
            });
            match locked {
                Ok(true) => break Ok(lock),
                Err(refused) if !matches!(refused.kind(), ErrorKind::Interrupted | ErrorKind::StaleNetworkFileHandle) =>
                    break Err(io::Error::new(refused.kind(), format!("could not lock `{}`: {refused}", self.path.display()))),
                Ok(_) | Err(_) => {}
            }
        }
    }
}

#[derive(Debug)]
pub struct Lock {
    file: fs_err::File,
}

impl Lock {
    pub const fn file(&self) -> &fs_err::File { &self.file }
    pub fn path(&self) -> &Path { self.file.path() }
}

impl Drop for Lock {
    fn drop(&mut self) { drop(self.file.unlock()); }
}
