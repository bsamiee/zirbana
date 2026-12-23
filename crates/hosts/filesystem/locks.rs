use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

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
    path: PathBuf,
    access: Access,
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.access == Access::Exclusive {
            drop(fs_err::remove_file(&self.path));
        }
    }
}

impl Lock {
    pub fn acquire(path: &Path, access: Access) -> io::Result<Self> {
        let file = open(path)?;
        match access {
            Access::Shared => file.lock_shared(),
            Access::Exclusive => file.lock(),
        }?;
        if file.metadata()?.nlink() == 0 { Self::acquire(path, access) } else { Ok(Self { _file: file, path: path.to_owned(), access }) }
    }

    pub fn try_acquire(path: &Path, access: Access) -> io::Result<Option<Self>> {
        let file = open(path)?;
        match granted(&file, access)? {
            false => Ok(None),
            true if file.metadata()?.nlink() == 0 => Self::try_acquire(path, access),
            true => Ok(Some(Self { _file: file, path: path.to_owned(), access })),
        }
    }

    pub fn is_held(path: &Path) -> io::Result<bool> {
        match fs_err::File::open(path) {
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
