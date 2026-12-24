#[cfg(feature = "async-locks")]
use core::time::Duration;
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::Path;

#[cfg(feature = "async-locks")]
use backon::{BackoffBuilder, ExponentialBuilder};

use crate::directories;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub struct Lock {
    _file: File,
}

impl Lock {
    pub fn acquire(path: &Path, access: Access) -> io::Result<Self> {
        let file = open(path)?;
        match access {
            Access::Shared => file.lock_shared(),
            Access::Exclusive => file.lock(),
        }?;
        Ok(Self { _file: file })
    }

    #[cfg(feature = "async-locks")]
    pub async fn acquire_async(path: impl Into<std::path::PathBuf>, access: Access) -> io::Result<Self> {
        let path = path.into();
        let file = tokio::task::spawn_blocking(move || open(&path)).await.map_err(io::Error::from)??;
        let mut delays = ExponentialBuilder::new().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).without_max_times().build();
        while !granted(&file, access)? {
            tokio::time::sleep(delays.next().unwrap_or_default()).await;
        }
        Ok(Self { _file: file })
    }

    pub fn try_acquire(path: &Path, access: Access) -> io::Result<Option<Self>> {
        let file = open(path)?;
        Ok(granted(&file, access)?.then_some(Self { _file: file }))
    }

    pub fn is_held(path: &Path) -> io::Result<bool> {
        match fs_err::OpenOptions::new().read(true).write(true).open(path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            opened => granted(opened?.file(), Access::Exclusive).map(|granted| !granted),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn open(path: &Path) -> io::Result<File> {
    path.parent().filter(|parent| !parent.as_os_str().is_empty()).map(directories::create).transpose()?;
    fs_err::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map(File::from)
}

fn granted(file: &File, access: Access) -> io::Result<bool> {
    let attempt = match access {
        Access::Shared => file.try_lock_shared(),
        Access::Exclusive => file.try_lock(),
    };
    match attempt {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(source)) => Err(source),
    }
}
