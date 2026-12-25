#[cfg(feature = "async-locks")]
use core::time::Duration;
use std::fs::TryLockError;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[cfg(feature = "async-locks")]
use backon::{BackoffBuilder, ExponentialBuilder};

#[cfg(feature = "async-locks")]
use crate::blocking;
use crate::{directories, existing};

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
            let asked = path.clone();
            if let Some(lock) = blocking(move || Self::try_acquire(&asked, access)).await? {
                return Ok(lock);
            }
            tokio::time::sleep(delays.next().unwrap_or_default()).await;
        }
    }

    pub fn try_acquire(path: &Path, access: Access) -> io::Result<Option<Self>> {
        let lock = Self::open(path)?;
        Ok((lock.is_granted(access)? && lock.file.metadata()?.nlink() > 0).then_some(lock))
    }

    pub fn is_held(path: &Path) -> io::Result<bool> {
        let held = existing(fs_err::File::open(path))?;
        held.map_or(Ok(false), |file| Self { file }.is_granted(Access::Exclusive).map(|granted| !granted))
    }

    fn open(path: &Path) -> io::Result<Self> {
        path.parent().filter(|parent| !parent.as_os_str().is_empty()).map(directories::create).transpose()?;
        fs_err::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map(|file| Self { file })
    }

    fn is_granted(&self, access: Access) -> io::Result<bool> {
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
