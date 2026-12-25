use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::{io, thread};

use zirbana_filesystem::{existing, replace, replacement};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Tree {
    Absent,
    File(u32, Vec<u8>),
    Link(PathBuf),
    Folder(u32, BTreeMap<OsString, Self>),
}

impl Tree {
    pub(super) fn folder<const LENGTH: usize>(entries: [(&str, Self); LENGTH]) -> Self { Self::Folder(0o755, entries.map(|(name, held)| (name.into(), held)).into()) }

    pub(super) fn plant(&self, path: &Path) -> io::Result<()> {
        match self {
            Self::Absent => Ok(()),
            Self::File(mode, bytes) => replace(path, *mode, bytes.as_slice()),
            Self::Link(target) => replacement::link(target, path),
            Self::Folder(mode, entries) => {
                fs_err::create_dir_all(path)?;
                entries.iter().try_for_each(|(name, held)| held.plant(&path.join(name)))?;
                fs_err::set_permissions(path, Permissions::from_mode(*mode))
            }
        }
    }

    pub(super) fn at(path: &Path) -> io::Result<Self> {
        let Some(held) = existing(fs_err::symlink_metadata(path))? else { return Ok(Self::Absent) };
        let mode = held.permissions().mode() & 0o777;
        match held.file_type() {
            kind if kind.is_symlink() => fs_err::read_link(path).map(Self::Link),
            kind if kind.is_dir() => {
                let entries = fs_err::read_dir(path)?.map(|entry| entry.and_then(|entry| Ok((entry.file_name(), Self::at(&entry.path())?))));
                entries.collect::<io::Result<_>>().map(|nested| Self::Folder(mode, nested))
            }
            _ => fs_err::read(path).map(|bytes| Self::File(mode, bytes)),
        }
    }
}

pub(super) fn watched<T: Send>(work: impl FnOnce() -> T + Send, read: impl Fn() -> io::Result<()>) -> io::Result<T> {
    thread::scope(|scope| {
        let working = scope.spawn(work);
        while !working.is_finished() {
            read()?;
        }
        Ok(working.join().unwrap_or_else(|panic| resume_unwind(panic)))
    })
}
