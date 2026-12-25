use core::hash::BuildHasher;
use core::slice;
use std::ffi::OsStr;
use std::fs::{FileTimes, Metadata, Permissions};
use std::hash::RandomState;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{self, Path, PathBuf};

use atomic_write_file::{AtomicWriteFile, unix};
use fs_err::os::unix::fs::{chown, symlink};
use rustix::fs::{Access, AtFlags, CWD, RenameFlags, accessat, renameat_with};
use tempfile::TempDir;
use walkdir::WalkDir;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    Keep,
    Exchange,
}

#[derive(Debug)]
struct Staged {
    beside: PathBuf,
    path: PathBuf,
}

impl Staged {
    fn commit(&self, staged: Option<&Metadata>) -> io::Result<Option<&Path>> {
        let Self { beside, path } = self;
        let held = existing(fs_err::symlink_metadata(path))?;
        let changed = (staged.is_some() || held.is_some()).then(|| parent(path));
        let in_turn = |refused: io::Error| match refused.kind() {
            ErrorKind::CrossesDevices | ErrorKind::InvalidInput | ErrorKind::Unsupported => {
                clear(path)?;
                staged.map_or(Ok(()), |_| fs_err::rename(beside, path))
            }
            _ => Err(refused),
        };
        let committed = match (staged, held) {
            (None, None) => Ok(()),
            (None, Some(held)) if held.is_dir() => fs_err::rename(path, beside).or_else(in_turn),
            (None, Some(_)) => fs_err::remove_file(path),
            (Some(staged), Some(held)) if staged.is_dir() || held.is_dir() => renameat_with(CWD, beside, CWD, path, RenameFlags::EXCHANGE).map_err(unreplaced(path)).or_else(in_turn),
            (Some(_), _) => fs_err::rename(beside, path),
        };
        committed.map(|()| changed)
    }
}

impl Drop for Staged {
    fn drop(&mut self) { drop(clear(&self.beside)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> { open(file, mode, true) }

pub fn replace(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(file, mode, true, source) }

pub fn create(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(file, mode, false, source) }

fn open(file: &Path, mode: u32, keeps_owner: bool) -> io::Result<AtomicWriteFile> {
    let file = named(file)?;
    directories::create(parent(&file))?;
    let mut options = AtomicWriteFile::options();
    let options = unix::OpenOptionsExt::try_preserve_owner(unix::OpenOptionsExt::preserve_mode(&mut options, false), keeps_owner).mode(mode);
    options.open(&file).map_err(unreplaced(&file))
}

fn write(file: &Path, mode: u32, keeps_owner: bool, mut source: impl Read) -> io::Result<()> {
    let mut staged = open(file, mode, keeps_owner)?;
    let written = io::copy(&mut source, &mut staged).and_then(|_| staged.set_permissions(Permissions::from_mode(mode)));
    written.and_then(|()| staged.commit()).map_err(unreplaced(file))
}

// --- [ENTRIES]

pub fn place(placements: impl IntoIterator<Item = Placement>) -> io::Result<()> {
    let batch = format!(".{:016x}", RandomState::new().hash_one(()));
    let staged = placements.into_iter().enumerate().try_fold(Vec::<Staged>::new(), |mut staged, (index, Placement { path, content })| {
        let path = named(&path)?;
        let within = staged.iter().rev().find_map(|outer| path.strip_prefix(&outer.path).ok().map(|rest| outer.beside.iter().chain(rest).collect::<PathBuf>()));
        match within {
            Some(at) => {
                clear(&at)?;
                fill(&at, content, &batch)?;
                existing(directories::sync(parent(&at)))?;
            }
            None => {
                let held = existing(fs_err::symlink_metadata(&path))?;
                let loses_folder = held.as_ref().is_some_and(Metadata::is_dir) && matches!(content, Content::File { .. } | Content::Link(_));
                (!loses_folder).ok_or(ErrorKind::IsADirectory).map_err(unreplaced(&path))?;
                held.map(|_| accessat(CWD, parent(&path), Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS)).transpose().map_err(unreplaced(&path))?;
                let entry = Staged { beside: path.with_file_name(format!("{batch}.{index}")), path };
                fill(&entry.beside, content, &batch)?;
                staged.push(entry);
            }
        }
        Ok::<_, io::Error>(staged)
    })?;
    commit(&staged)
}

pub fn publish(staged: TempDir, path: &Path, taken: Taken) -> io::Result<()> {
    let path = named(path)?;
    WalkDir::new(staged.path()).contents_first(true).into_iter().try_for_each(|entry| match entry? {
        held if held.file_type().is_dir() || held.file_type().is_file() => directories::sync(held.path()),
        _ => Ok(()),
    })?;
    let entry = Staged { beside: staged.keep(), path };
    match taken {
        Taken::Exchange => commit(slice::from_ref(&entry)),
        Taken::Keep => match fs_err::rename(&entry.beside, &entry.path) {
            Err(held) if matches!(held.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists) => Ok(()),
            published => published.and_then(|()| directories::sync(parent(&entry.path))),
        },
    }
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
        Content::Copy(source) => existing(fs_err::symlink_metadata(&source))?.map_or(Ok(()), |held| folder().and_then(|()| duplicate(&source, &held, at, batch))),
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
        _ => fs_err::copy(source, at).map(drop)?,
    }
    match chown(at, Some(held.uid()), Some(held.gid())) {
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => Ok(()),
        owned => owned,
    }?;
    let copied = fs_err::File::open(at)?;
    copied.set_permissions(held.permissions())?;
    copied.set_times(FileTimes::new().set_accessed(held.accessed()?).set_modified(held.modified()?))?;
    copied.sync_all()
}

fn commit(staged: &[Staged]) -> io::Result<()> {
    let found = staged.iter().map(|entry| existing(fs_err::symlink_metadata(&entry.beside)).map(|held| (entry, held))).collect::<io::Result<Vec<_>>>()?;
    found.chunk_by(|(left, _), (right, _)| left.path.parent() == right.path.parent()).try_for_each(|folder| {
        let changed = folder.iter().try_fold(None, |changed, (entry, held)| entry.commit(held.as_ref()).map(|parent| parent.or(changed)))?;
        changed.map_or(Ok(()), directories::sync)
    })?;
    staged.iter().try_for_each(|entry| clear(&entry.beside))
}

fn clear(path: &Path) -> io::Result<()> {
    match existing(fs_err::symlink_metadata(path))? {
        None => Ok(()),
        Some(held) if held.is_dir() => fs_err::remove_dir_all(path),
        Some(_) => fs_err::remove_file(path),
    }
}

// --- [PATHS]

fn named(path: &Path) -> io::Result<PathBuf> {
    path.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("`{}` names no file or folder", path.display())))?;
    Ok(path::absolute(path)?.components().collect())
}

fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }

fn unreplaced<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> io::Error {
    move |source| {
        let source = source.into();
        io::Error::new(source.kind(), format!("could not replace `{}`: {source}", path.display()))
    }
}
