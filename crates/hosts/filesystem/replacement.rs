use core::hash::BuildHasher;
use core::mem::{self, DropGuard};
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

use crate::existing;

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub fn replace(file: &Path, mode: u32, source: impl Read) -> io::Result<()> {
    let staged = beside(file)?;
    existing(fs_err::symlink_metadata(file))?.map_or(Ok(()), |former| give(staged.path(), &former))?;
    write(staged, file, mode, source)
}

pub fn create(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(beside(file)?, file, mode, source) }

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> { unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(prepared(file)?) }

pub(crate) fn beside(file: &Path) -> io::Result<NamedTempFile> { NamedTempFile::new_in(parent(&prepared(file)?)) }

fn write(mut staged: NamedTempFile, file: &Path, mode: u32, mut source: impl Read) -> io::Result<()> {
    io::copy(&mut source, &mut staged).map_err(unreplaced(file))?;
    commit(staged, file, mode)
}

pub(crate) fn commit(staged: NamedTempFile, file: &Path, mode: u32) -> io::Result<()> {
    let written = staged.as_file().set_permissions(Permissions::from_mode(mode)).and_then(|()| staged.as_file().sync_all());
    written.and_then(|()| Ok(staged.persist(file)?)).map_err(unreplaced(file))?;
    sync(parent(&path::absolute(file)?))
}

// --- [ENTRIES]

pub fn place(placements: impl IntoIterator<Item = Placement>) -> io::Result<()> {
    let batch = format!(".{:016x}", RandomState::new().hash_one(()));
    let mut disposable = DropGuard::new(Vec::new(), |hidden: Vec<PathBuf>| hidden.iter().for_each(|beside| drop(clear(beside))));
    let staged = placements.into_iter().enumerate().try_fold(Vec::<(PathBuf, PathBuf)>::new(), |mut staged, (index, Placement { path, content })| {
        path.file_name().ok_or(ErrorKind::InvalidInput).map_err(unreplaced(&path))?;
        let path = path::absolute(path)?.components().collect::<PathBuf>();
        let content = match content {
            Content::Copy(source) if existing(fs_err::symlink_metadata(&source))?.is_none() => Content::Absent,
            stated => stated,
        };
        let within = staged.iter().rev().find_map(|(beside, outer)| path.strip_prefix(outer).ok().map(|rest| (beside, beside.iter().chain(rest).collect::<PathBuf>())));
        match within {
            Some((outer, at)) if parent(&at).ancestors().take_while(|folder| folder.starts_with(outer)).any(|folder| fs_err::read_link(folder).is_ok()) =>
                (content == Content::Absent).ok_or(ErrorKind::NotADirectory).map_err(unreplaced(&path))?,
            Some((_, at)) => {
                clear(&at)?;
                fill(&at, content, &batch)?;
                existing(sync(parent(&at)))?;
            }
            None => {
                match (existing(fs_err::symlink_metadata(&path))?, &content) {
                    (Some(held), Content::File { .. } | Content::Link(_)) if held.is_dir() => Err(ErrorKind::IsADirectory.into()),
                    (Some(_), Content::Absent) => accessat(CWD, parent(&path), Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from),
                    _ => Ok(()),
                }
                .map_err(unreplaced(&path))?;
                let beside = path.with_file_name(format!("{batch}.{index}"));
                disposable.push(beside.clone());
                fill(&beside, content, &batch)?;
                staged.push((beside, path));
            }
        }
        Ok::<_, io::Error>(staged)
    })?;
    let found = staged.iter().map(|(beside, path)| Ok((beside, path, existing(fs_err::symlink_metadata(beside))?))).collect::<io::Result<Vec<_>>>()?;
    found.chunk_by(|(_, left, _), (_, right, _)| parent(left) == parent(right)).try_for_each(|folder| {
        folder.iter().try_for_each(|(beside, path, held)| swap(beside, path, held.as_ref(), || Ok(mem::take(&mut *disposable))).map(|()| disposable.clear()))?;
        folder.first().map_or(Ok(()), |(_, path, _)| existing(sync(parent(path))).map(drop))
    })?;
    staged.iter().map(|(beside, _)| clear(beside)).fold(Ok(()), Result::and)
}

pub(crate) fn swap<T>(beside: &Path, path: &Path, staged: Option<&Metadata>, before_deletion: impl FnOnce() -> io::Result<T>) -> io::Result<()> {
    let delete = |refused: io::Error| match refused.kind() {
        ErrorKind::CrossesDevices | ErrorKind::InvalidInput | ErrorKind::Unsupported => before_deletion().and_then(|_| sync(parent(path))).and_then(|()| clear(path)),
        _ => Err(refused),
    };
    match (staged, existing(fs_err::symlink_metadata(path))?) {
        (None, Some(held)) if held.is_dir() => fs_err::rename(path, beside).or_else(delete),
        (None, _) => clear(path),
        (Some(staged), Some(held)) if staged.is_dir() || held.is_dir() => {
            let exchanged = renameat_with(CWD, beside, CWD, path, RenameFlags::EXCHANGE).map_err(unreplaced(path));
            exchanged.or_else(|refused| delete(refused).and_then(|()| fs_err::rename(beside, path)))
        }
        (Some(_), _) => fs_err::rename(beside, path),
    }
}

fn fill(at: &Path, content: Content, batch: &str) -> io::Result<()> {
    (content != Content::Absent).then(|| prepared(at)).transpose()?;
    match content {
        Content::Absent => Ok(()),
        Content::File { bytes, mode } => {
            let mut file = fs_err::os::unix::fs::OpenOptionsExt::mode(fs_err::OpenOptions::new().write(true).create_new(true), mode).open(at)?;
            file.write_all(&bytes)?;
            file.set_permissions(Permissions::from_mode(mode))?;
            file.sync_all()
        }
        Content::Link(target) => symlink(target, at),
        Content::Copy(source) => duplicate(&source, &fs_err::symlink_metadata(&source)?, at, batch),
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
    sync(at)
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

// --- [FOLDERS]

pub fn create_folder(folder: &Path) -> io::Result<()> {
    let folder = path::absolute(folder)?;
    let missing = folder.ancestors().take_while(|held| !fs_err::exists(held).unwrap_or(false)).count();
    fs_err::create_dir_all(&folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(sync)
}

pub(crate) fn prepared(file: &Path) -> io::Result<PathBuf> {
    let file = path::absolute(file)?;
    create_folder(parent(&file)).map(|()| file)
}

pub(crate) fn sync(folder: &Path) -> io::Result<()> { fs_err::File::open(folder)?.sync_all() }

pub(crate) fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }

fn unreplaced<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> io::Error {
    move |source| {
        let source = source.into();
        io::Error::new(source.kind(), format!("could not replace `{}`: {source}", path.display()))
    }
}
