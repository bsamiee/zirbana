#[cfg(feature = "async-locks")]
use core::time::Duration;
use std::{fs::TryLockError, io, os::unix::fs::MetadataExt, path::Path};

#[cfg(feature = "async-locks")]
use backon::{BackoffBuilder, ExponentialBuilder};

use crate::{existing, replacement::prepare_parent};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub struct Lock {
    file: fs_err::File,
}

impl Lock {
    fn open(path: &Path) -> io::Result<Self> { fs_err::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(prepare_parent(path)?).map(|file| Self { file }) }

    pub fn acquire(path: &Path, access: Access) -> io::Result<Self> {
        let lock = Self::open(path)?;
        match access {
            Access::Shared => lock.file.lock_shared(),
            Access::Exclusive => lock.file.lock(),
        }?;
        Ok(lock)
    }

    #[cfg(feature = "async-locks")]
    pub async fn acquire_async(path: impl Into<std::path::PathBuf>, access: Access) -> io::Result<Self> {
        let path = path.into();
        let mut delays = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().with_jitter().build();
        loop {
            let path = path.clone();
            match crate::blocking(move || Self::try_acquire(&path, access)).await? {
                Some(lock) => break Ok(lock),
                None => tokio::time::sleep(delays.next().unwrap_or_default()).await,
            }
        }
    }

    pub fn try_acquire(path: &Path, access: Access) -> io::Result<Option<Self>> {
        let lock = Self::open(path)?;
        Ok((lock.try_lock(access)? && lock.file.metadata()?.nlink() > 0).then_some(lock))
    }

    pub fn is_held(path: &Path) -> io::Result<bool> { existing(fs_err::File::open(path))?.map_or(Ok(false), |file| Self { file }.try_lock(Access::Shared).map(|acquired| !acquired)) }

    fn try_lock(&self, access: Access) -> io::Result<bool> {
        let attempt = match access {
            Access::Shared => self.file.try_lock_shared(),
            Access::Exclusive => self.file.try_lock(),
        };
        match attempt {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(source)) => Err(io::Error::new(source.kind(), format!("could not lock `{}`: {source}", self.file.path().display()))),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) { drop(self.file.unlock()); }
}
