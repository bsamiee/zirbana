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
pub enum Content {
    Absent,
    File { bytes: Vec<u8>, mode: u32 },
    Link(PathBuf),
    Copy(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub path: PathBuf,
    pub content: Content,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn replacement_error<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> io::Error {
    move |source| {
        let source = source.into();
        io::Error::new(source.kind(), format!("could not replace `{}`: {source}", path.display()))
    }
}

fn preserve_owner(destination: &Path, metadata: &Metadata) -> io::Result<()> {
    chown(destination, Some(metadata.uid()), Some(metadata.gid())).or_else(|error| (error.kind() == ErrorKind::PermissionDenied).ok_or(error))
}

// --- [FILES]

pub fn replace(file: &Path, mode: u32, source: impl Read) -> io::Result<()> {
    let staged = temporary_file(file)?;
    existing(fs_err::symlink_metadata(file))?.map(|metadata| preserve_owner(staged.path(), &metadata)).transpose()?;
    write(staged, file, mode, source)
}

pub fn create(file: &Path, mode: u32, source: impl Read) -> io::Result<()> { write(temporary_file(file)?, file, mode, source) }

pub fn stage(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> { unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(prepare_parent(file)?) }

pub(super) fn temporary_file(file: &Path) -> io::Result<NamedTempFile> { NamedTempFile::new_in(parent(&prepare_parent(file)?)) }

fn write(mut staged: NamedTempFile, file: &Path, mode: u32, mut source: impl Read) -> io::Result<()> {
    io::copy(&mut source, &mut staged).map_err(replacement_error(file))?;
    commit(staged, file, mode)
}

pub(super) fn commit(staged: NamedTempFile, file: &Path, mode: u32) -> io::Result<()> {
    let temporary = staged.as_file();
    temporary.set_permissions(Permissions::from_mode(mode)).and_then(|()| temporary.sync_all()).and_then(|()| staged.persist(file).map_err(io::Error::from)).map_err(replacement_error(file))?;
    sync(parent(&path::absolute(file)?))
}

// --- [BATCHES]

pub fn place(placements: impl IntoIterator<Item = Placement>) -> io::Result<()> {
    let batch = format!(".{:016x}", RandomState::new().hash_one(()));
    let mut cleanup = DropGuard::new(Vec::new(), |paths: Vec<PathBuf>| paths.iter().for_each(|path| drop(clear(path))));
    let mut staged = Vec::<(PathBuf, PathBuf)>::new();
    placements.into_iter().enumerate().try_for_each(|(index, Placement { path, content })| {
        path.file_name().ok_or(ErrorKind::InvalidInput).map_err(replacement_error(&path))?;
        let path = path::absolute(path)?.components().collect::<PathBuf>();
        let content = match content {
            Content::Copy(source) if existing(fs_err::symlink_metadata(&source))?.is_none() => Content::Absent,
            content => content,
        };
        let within = staged.iter().rev().find_map(|(temporary, outer)| path.strip_prefix(outer).ok().map(|rest| (temporary, temporary.iter().chain(rest).collect::<PathBuf>())));
        match within {
            Some((outer, destination)) if parent(&destination).ancestors().take_while(|folder| folder.starts_with(outer)).any(|folder| fs_err::read_link(folder).is_ok()) =>
                (content == Content::Absent).ok_or(ErrorKind::NotADirectory).map_err(replacement_error(&path))?,
            Some((_, destination)) => {
                clear(&destination)?;
                stage_content(&destination, content, &batch)?;
                existing(sync(parent(&destination)))?;
            }
            None => {
                match (existing(fs_err::symlink_metadata(&path))?, &content) {
                    (Some(metadata), Content::File { .. } | Content::Link(_)) if metadata.is_dir() => Err(ErrorKind::IsADirectory.into()),
                    (Some(_), Content::Absent) => accessat(CWD, parent(&path), Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from),
                    _ => Ok(()),
                }
                .map_err(replacement_error(&path))?;
                let temporary = path.with_file_name(format!("{batch}.{index}"));
                cleanup.push(temporary.clone());
                stage_content(&temporary, content, &batch)?;
                staged.push((temporary, path));
            }
        }
        Ok::<_, io::Error>(())
    })?;
    let entries = staged.iter().map(|(temporary, path)| Ok((temporary, path, existing(fs_err::symlink_metadata(temporary))?))).collect::<io::Result<Vec<_>>>()?;
    entries.chunk_by(|(_, left, _), (_, right, _)| parent(left) == parent(right)).try_for_each(|folder| {
        folder.iter().try_for_each(|(temporary, path, metadata)| swap(temporary, path, metadata.as_ref(), || Ok(mem::take(&mut *cleanup))).inspect(|()| cleanup.clear()))?;
        folder.first().map_or(Ok(()), |(_, path, _)| existing(sync(parent(path))).map(drop))
    })?;
    staged.iter().map(|(temporary, _)| clear(temporary)).fold(Ok(()), Result::and)
}

pub(super) fn swap<T>(temporary: &Path, path: &Path, staged: Option<&Metadata>, before_deletion: impl FnOnce() -> io::Result<T>) -> io::Result<()> {
    let delete = |refused: io::Error| match refused.kind() {
        ErrorKind::CrossesDevices | ErrorKind::InvalidInput | ErrorKind::Unsupported => before_deletion().and_then(|_| sync(parent(path))).and_then(|()| clear(path)),
        _ => Err(refused),
    };
    match (staged, existing(fs_err::symlink_metadata(path))?) {
        (None, Some(metadata)) if metadata.is_dir() => fs_err::rename(path, temporary).or_else(delete),
        (None, _) => clear(path),
        (Some(staged), Some(metadata)) if staged.is_dir() || metadata.is_dir() => {
            let exchanged = renameat_with(CWD, temporary, CWD, path, RenameFlags::EXCHANGE).map_err(replacement_error(path));
            exchanged.or_else(|refused| delete(refused).and_then(|()| fs_err::rename(temporary, path)))
        }
        (Some(_), _) => fs_err::rename(temporary, path),
    }
}

fn stage_content(destination: &Path, content: Content, batch: &str) -> io::Result<()> {
    (content != Content::Absent).then(|| prepare_parent(destination)).transpose()?;
    match content {
        Content::Absent => Ok(()),
        Content::File { bytes, mode } => {
            let mut file = fs_err::os::unix::fs::OpenOptionsExt::mode(fs_err::OpenOptions::new().write(true).create_new(true), mode).open(destination)?;
            file.write_all(&bytes)?;
            file.set_permissions(Permissions::from_mode(mode))?;
            file.sync_all()
        }
        Content::Link(target) => symlink(target, destination),
        Content::Copy(source) => copy_entry(&source, &fs_err::symlink_metadata(&source)?, destination, batch),
    }
}

fn copy_entry(source: &Path, metadata: &Metadata, destination: &Path, batch: &str) -> io::Result<()> {
    let finish = || preserve_owner(destination, metadata).and_then(|()| fs_err::set_permissions(destination, metadata.permissions())).and_then(|()| sync(destination));
    match metadata.file_type() {
        kind if kind.is_dir() => {
            fs_err::create_dir(destination)?;
            fs_err::set_permissions(destination, Permissions::from_mode(0o700))?;
            let is_staged = |entry: &fs_err::DirEntry| Path::new(&entry.file_name()).file_stem() == Some(OsStr::new(batch));
            let mut entries = fs_err::read_dir(source)?.filter(|entry| !entry.as_ref().is_ok_and(is_staged));
            entries.try_for_each(|entry| entry.and_then(|entry| copy_entry(&entry.path(), &entry.metadata()?, &destination.join(entry.file_name()), batch)))?;
            finish()
        }
        _ if fs_err::hard_link(source, destination).is_ok() => Ok(()),
        kind if kind.is_symlink() => symlink(fs_err::read_link(source)?, destination),
        kind if kind.is_file() => fs_err::copy(source, destination).and_then(|_| finish()),
        _ => Err(ErrorKind::Unsupported).map_err(replacement_error(source)),
    }
}

pub(super) fn clear(path: &Path) -> io::Result<()> {
    match existing(fs_err::symlink_metadata(path))? {
        None => Ok(()),
        Some(metadata) if metadata.is_dir() => fs_err::remove_dir_all(path),
        Some(_) => fs_err::remove_file(path),
    }
}

// --- [FOLDERS]

pub fn create_folder(folder: &Path) -> io::Result<()> {
    let folder = path::absolute(folder)?;
    let missing = folder.ancestors().take_while(|ancestor| !fs_err::exists(ancestor).unwrap_or(false)).count();
    fs_err::create_dir_all(&folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(sync)
}

pub(super) fn prepare_parent(file: &Path) -> io::Result<PathBuf> {
    let file = path::absolute(file)?;
    create_folder(parent(&file)).map(|()| file)
}

pub(super) fn sync(path: &Path) -> io::Result<()> { fs_err::File::open(path)?.sync_all() }

pub(super) fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }
