use core::hash::BuildHasher;
use std::ffi::OsStr;
use std::fs::{Metadata, Permissions};
use std::hash::RandomState;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{self, Path, PathBuf};

use atomic_write_file::{AtomicWriteFile, unix};
use fs_err::os::unix::fs::{chown, symlink};
use rustix::fs::{Access, AtFlags, CWD, RenameFlags, accessat, renameat_with};
use tempfile::NamedTempFile;

use crate::{directories, existing};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub path: PathBuf,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Absent,
    File { bytes: Vec<u8>, mode: u32 },
    Link(PathBuf),
    Copy(PathBuf),
}

pub(crate) struct Staged {
    pub(crate) beside: PathBuf,
    pub(crate) path: PathBuf,
}

impl Staged {
    pub(crate) fn commit(&self, staged: Option<&Metadata>) -> io::Result<()> {
        let Self { beside, path } = self;
        let moved = match (staged, existing(fs_err::symlink_metadata(path))?) {
            (None, None) => Ok(()),
            (None, Some(held)) if held.is_dir() => fs_err::rename(path, beside),
            (None, Some(_)) => fs_err::remove_file(path),
            (Some(staged), Some(held)) if staged.is_dir() || held.is_dir() => renameat_with(CWD, beside, CWD, path, RenameFlags::EXCHANGE).map_err(unreplaced(path)),
            (Some(_), _) => fs_err::rename(beside, path),
        };
        moved.or_else(|refused| match refused.kind() {
            ErrorKind::CrossesDevices | ErrorKind::InvalidInput | ErrorKind::Unsupported => clear(path).and_then(|()| staged.map_or(Ok(()), |_| fs_err::rename(beside, path))),
            _ => Err(refused),
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) { drop(clear(&self.beside)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub fn replace(file: &Path, mode: u32, source: impl Read) -> io::Result<()> {
    let staged = beside(file)?;
    existing(fs_err::symlink_metadata(file))?.map_or(Ok(()), |former| give(staged.path(), &former))?;
    write(staged, file, mode, source)
}

pub fn create(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(beside(file)?, file, mode, source) }

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> {
    let file = path::absolute(file)?;
    directories::create(parent(&file))?;
    unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&file)
}

pub(crate) fn beside(file: &Path) -> io::Result<NamedTempFile> {
    let file = path::absolute(file)?;
    directories::create(parent(&file))?;
    NamedTempFile::new_in(parent(&file))
}

fn write(mut staged: NamedTempFile, file: &Path, mode: u32, mut source: impl Read) -> io::Result<()> {
    io::copy(&mut source, &mut staged).map_err(unreplaced(file))?;
    commit(staged, file, mode)
}

pub(crate) fn commit(staged: NamedTempFile, file: &Path, mode: u32) -> io::Result<()> {
    let written = staged.as_file().set_permissions(Permissions::from_mode(mode)).and_then(|()| staged.as_file().sync_all());
    written.and_then(|()| Ok(staged.persist(file)?)).map_err(unreplaced(file))?;
    directories::sync(parent(&path::absolute(file)?))
}

// --- [ENTRIES]

pub fn place(placements: impl IntoIterator<Item = Placement>) -> io::Result<()> {
    let batch = format!(".{:016x}", RandomState::new().hash_one(()));
    let staged = placements.into_iter().enumerate().try_fold(Vec::<Staged>::new(), |mut staged, (index, Placement { path, content })| {
        path.file_name().ok_or(ErrorKind::InvalidInput).map_err(unreplaced(&path))?;
        let path = path::absolute(path)?.components().collect::<PathBuf>();
        let content = match content {
            Content::Copy(source) if existing(fs_err::symlink_metadata(&source))?.is_none() => Content::Absent,
            stated => stated,
        };
        let within = staged.iter().rev().find_map(|outer| path.strip_prefix(&outer.path).ok().map(|rest| (&outer.beside, outer.beside.iter().chain(rest).collect::<PathBuf>())));
        let is_linked = |folder: &Path| fs_err::symlink_metadata(folder).is_ok_and(|held| held.is_symlink());
        match within {
            Some((outer, at)) if parent(&at).ancestors().take_while(|folder| folder.starts_with(outer)).any(is_linked) =>
                (content == Content::Absent).ok_or(ErrorKind::NotADirectory).map_err(unreplaced(&path))?,
            Some((_, at)) => {
                clear(&at)?;
                fill(&at, content, &batch)?;
                existing(directories::sync(parent(&at)))?;
            }
            None => {
                match (existing(fs_err::symlink_metadata(&path))?, &content) {
                    (Some(held), Content::File { .. } | Content::Link(_)) if held.is_dir() => Err(ErrorKind::IsADirectory.into()),
                    (Some(_), Content::Absent) => accessat(CWD, parent(&path), Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from),
                    _ => Ok(()),
                }
                .map_err(unreplaced(&path))?;
                staged.push(Staged { beside: path.with_file_name(format!("{batch}.{index}")), path });
                staged.last().map_or(Ok(()), |entry| fill(&entry.beside, content, &batch))?;
            }
        }
        Ok::<_, io::Error>(staged)
    })?;
    let found = staged.iter().map(|entry| existing(fs_err::symlink_metadata(&entry.beside)).map(|held| (entry, held))).collect::<io::Result<Vec<_>>>()?;
    found.chunk_by(|(left, _), (right, _)| parent(&left.path) == parent(&right.path)).try_for_each(|folder| {
        folder.iter().try_for_each(|(entry, held)| entry.commit(held.as_ref()))?;
        folder.first().map_or(Ok(()), |(entry, _)| existing(directories::sync(parent(&entry.path))).map(drop))
    })?;
    staged.iter().try_for_each(|entry| clear(&entry.beside))
}

fn fill(at: &Path, content: Content, batch: &str) -> io::Result<()> {
    let folder = || directories::create(parent(at));
    match content {
        Content::Absent => Ok(()),
        Content::File { bytes, mode } => {
            folder()?;
            let mut options = fs_err::OpenOptions::new();
            options.write(true).create_new(true).options_mut().mode(mode);
            let mut file = options.open(at)?;
            file.write_all(&bytes)?;
            file.set_permissions(Permissions::from_mode(mode))?;
            file.sync_all()
        }
        Content::Link(target) => folder().and_then(|()| symlink(target, at)),
        Content::Copy(source) => folder().and_then(|()| duplicate(&source, &fs_err::symlink_metadata(&source)?, at, batch)),
    }
}

fn duplicate(source: &Path, held: &Metadata, at: &Path, batch: &str) -> io::Result<()> {
    match held.file_type() {
        kind if kind.is_dir() => {
            fs_err::create_dir(at)?;
            fs_err::set_permissions(at, Permissions::from_mode(0o700))?;
            let is_staged = |entry: &fs_err::DirEntry| Path::new(&entry.file_name()).file_stem() == Some(OsStr::new(batch));
            let mut entries = fs_err::read_dir(source)?.filter(|entry| !entry.as_ref().is_ok_and(is_staged));
            entries.try_for_each(|entry| entry.and_then(|entry| duplicate(&entry.path(), &entry.metadata()?, &at.join(entry.file_name()), batch)))?;
        }
        _ if fs_err::hard_link(source, at).is_ok() => return Ok(()),
        kind if kind.is_symlink() => return symlink(fs_err::read_link(source)?, at),
        kind if kind.is_file() => fs_err::copy(source, at).map(drop)?,
        _ => return Err(ErrorKind::Unsupported).map_err(unreplaced(source)),
    }
    give(at, held)?;
    fs_err::set_permissions(at, held.permissions())?;
    directories::sync(at)
}

fn give(at: &Path, held: &Metadata) -> io::Result<()> {
    match chown(at, Some(held.uid()), Some(held.gid())) {
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => Ok(()),
        owned => owned,
    }
}

pub(crate) fn clear(path: &Path) -> io::Result<()> {
    match existing(fs_err::symlink_metadata(path))? {
        None => Ok(()),
        Some(held) if held.is_dir() => fs_err::remove_dir_all(path),
        Some(_) => fs_err::remove_file(path),
    }
}

// --- [PATHS]

pub(crate) fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }

fn unreplaced<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> io::Error {
    move |source| {
        let source = source.into();
        io::Error::new(source.kind(), format!("could not replace `{}`: {source}", path.display()))
    }
}
