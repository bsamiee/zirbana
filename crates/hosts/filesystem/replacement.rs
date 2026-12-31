use core::{hash::BuildHasher, iter, mem::DropGuard};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{Metadata, Permissions};
use std::hash::RandomState;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{self, Path, PathBuf};

use fs_err::os::unix::fs::{chown, symlink};
use rustix::fs::{Access, AtFlags, CWD, RenameFlags, accessat, renameat_with};
use secrecy::{ExposeSecret, SecretSlice};
use tempfile::{Builder, NamedTempFile};

use crate::{Owner, existing};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Source {
    Bytes(SecretSlice<u8>),
    File(PathBuf),
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bytes(bytes), Self::Bytes(other)) => bytes.expose_secret() == other.expose_secret(),
            (Self::File(path), Self::File(other)) => path == other,
            (Self::Bytes(_), Self::File(_)) | (Self::File(_), Self::Bytes(_)) => false,
        }
    }
}

impl Eq for Source {}

impl Source {
    pub fn length(&self) -> io::Result<u64> {
        match self {
            Self::Bytes(bytes) => Ok(bytes.expose_secret().len() as u64),
            Self::File(path) => {
                let metadata = fs_err::metadata(path)?;
                metadata.is_file().then_some(metadata.len()).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("`{}` is no regular file", path.display())))
            }
        }
    }

    fn write_to(&self, file: &mut fs_err::File) -> io::Result<()> {
        match self {
            Self::Bytes(bytes) => file.write_all(bytes.expose_secret()),
            Self::File(path) => {
                let length = self.length()?;
                let copied = io::copy(&mut fs_err::File::open(path)?, file)?;
                (copied == length).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, format!("`{}` changed while it was read", path.display())))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Absent,
    File { source: Source, mode: u32, owner: Option<Owner> = None },
    Link(PathBuf),
    Copy(PathBuf),
}

impl Content {
    pub fn file(bytes: impl Into<Vec<u8>>, mode: u32) -> Self { Self::File { source: Source::Bytes(SecretSlice::from(Into::<Vec<u8>>::into(bytes))), mode, .. } }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::File { source: Source::Bytes(bytes), .. } => Some(bytes.expose_secret()),
            Self::File { source: Source::File(_), .. } | Self::Absent | Self::Link(_) | Self::Copy(_) => None,
        }
    }

    fn write(&self, destination: &Path, batch: &str) -> io::Result<()> {
        match self {
            Self::Absent => Ok(()),
            Self::File { source, mode, owner } => {
                let mut file = fs_err::os::unix::fs::OpenOptionsExt::mode(fs_err::OpenOptions::new().write(true).create_new(true), 0o600).open(prepare_parent(destination)?)?;
                source.write_to(&mut file)?;
                owner.as_ref().map_or(Ok(()), |owner| owner.give(destination))?;
                file.set_permissions(Permissions::from_mode(*mode))?;
                file.sync_all()
            }
            Self::Link(target) => symlink(target, prepare_parent(destination)?),
            Self::Copy(source) => copy_entry(source, &fs_err::symlink_metadata(source)?, &prepare_parent(destination)?, batch),
        }
    }
}

#[derive(Debug)]
pub struct Step {
    pub path: PathBuf,
    pub outer: Option<PathBuf>,
    pub content: Content,
    placement: PathBuf,
}

impl Step {
    fn outermost(&self) -> &Path { self.outer.as_ref().unwrap_or(&self.path) }
}

#[derive(Debug)]
pub struct Batch {
    pub steps: Vec<Step>,
}

impl Batch {
    pub fn new(files: impl IntoIterator<Item = (impl Into<PathBuf>, Content)>) -> io::Result<Self> {
        let resolved = |path: &Path| Path::new(".").join(path).components().collect::<PathBuf>();
        let steps = files.into_iter().try_fold(Vec::<Step>::new(), |mut steps, (path, content)| {
            let placement: PathBuf = path.into();
            placement.file_name().ok_or(ErrorKind::InvalidInput).map_err(replacement_error(&placement))?;
            let path = resolved(&placement);
            let outer = steps.iter().filter(|step| step.outer.is_none()).rfind(|step| path.starts_with(&step.path)).map(|step| step.path.clone());
            let content = match content {
                Content::Copy(source) => Content::Copy(resolved(&source)),
                content => content,
            };
            steps.push(Step { path, outer, content, placement });
            Ok::<_, io::Error>(steps)
        });
        Ok(Self { steps: steps? })
    }

    pub fn placements(self, changed: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> { self.steps.into_iter().filter(|step| changed.contains(step.outermost())).map(|step| step.placement).collect() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occupied {
    Refuse,
    Exchange,
}

#[derive(Clone, Copy)]
enum Action {
    Exchange,
    Remove,
    Rename,
}

struct Staged<'batch> {
    path: &'batch Path,
    content: &'batch Content,
    temporary: PathBuf,
}

impl Staged<'_> {
    fn write(&self, Step { path, outer, content, .. }: &Step, batch: &str) -> io::Result<()> {
        let inner = path.strip_prefix(self.path).map_err(io::Error::other)?;
        let destination = self.temporary.iter().chain(inner).collect::<PathBuf>();
        let link = parent(&destination).ancestors().take_while(|folder| folder.starts_with(&self.temporary)).find(|folder| fs_err::read_link(folder).is_ok());
        let content = match content {
            Content::Copy(source) if existing(fs_err::symlink_metadata(source))?.is_none() => &Content::Absent,
            content => content,
        };
        outer.as_ref().map_or_else(|| self.admits(content), |_| Ok(()))?;
        match (link, content) {
            (Some(_), Content::Absent) => Ok(()),
            (Some(_), Content::File { .. } | Content::Link(_) | Content::Copy(_)) => Err(ErrorKind::NotADirectory).map_err(replacement_error(path)),
            (None, _) => {
                clear(&destination)?;
                content.write(&destination, batch)?;
                inner.parent().map_or(Ok(()), |_| existing(sync(parent(&destination))).map(drop))
            }
        }
    }

    fn admits(&self, content: &Content) -> io::Result<()> {
        match (existing(fs_err::symlink_metadata(self.path))?, content) {
            (Some(current), Content::File { .. } | Content::Link(_)) if current.is_dir() => Err(ErrorKind::IsADirectory.into()),
            (Some(_), Content::Absent) => accessat(CWD, parent(self.path), Access::WRITE_OK | Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from),
            (Some(_), Content::File { .. } | Content::Link(_) | Content::Copy(_)) | (None, _) => Ok(()),
        }
        .map_err(replacement_error(self.path))
    }

    fn action(&self) -> io::Result<Option<Action>> {
        Ok(match (existing(fs_err::symlink_metadata(&self.temporary))?, existing(fs_err::symlink_metadata(self.path))?) {
            (None, None) => None,
            (None, Some(_)) => Some(Action::Remove),
            (Some(staged), Some(current)) if staged.is_dir() || current.is_dir() => Some(Action::Exchange),
            (Some(staged), Some(current)) if self.is_same(&staged, &current)? => None,
            (Some(_), _) => Some(Action::Rename),
        })
    }

    fn is_same(&self, staged: &Metadata, current: &Metadata) -> io::Result<bool> {
        let Self { path, content, temporary } = self;
        let has_group = !matches!(content, Content::File { owner: None, .. });
        let attributes = |file: &Metadata| (file.len(), file.mode(), file.uid(), has_group.then(|| file.gid()));
        let is_linked = (staged.dev(), staged.ino()) == (current.dev(), current.ino());
        let is_same_file = is_linked || staged.is_file() && attributes(staged) == attributes(current) && has_same_bytes(temporary, path)?;
        Ok(is_same_file || staged.is_symlink() && current.is_symlink() && fs_err::read_link(temporary)? == fs_err::read_link(path)?)
    }

    fn commit(&self, action: Action, cleanup: &mut BTreeSet<PathBuf>) -> io::Result<()> {
        let Self { path, temporary, .. } = self;
        let moved = match action {
            Action::Exchange => exchange(temporary, path),
            Action::Remove => existing(fs_err::rename(path, temporary)).map(drop),
            Action::Rename => return fs_err::rename(temporary, path),
        };
        match moved {
            Err(refused) if matches!(refused.kind(), ErrorKind::CrossesDevices | ErrorKind::InvalidInput | ErrorKind::Unsupported) => {
                cleanup.remove(temporary);
                sync(parent(path)).and_then(|()| clear(path))?;
                existing(fs_err::rename(temporary, path)).map(drop)
            }
            moved => moved.map(|()| _ = cleanup.remove(temporary)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn replacement_error<E: Into<io::Error>>(path: &Path) -> impl FnOnce(E) -> io::Error {
    move |source| {
        let source = source.into();
        io::Error::new(source.kind(), format!("could not replace `{}`: {source}", path.display()))
    }
}

fn has_same_bytes(staged: &Path, current: &Path) -> io::Result<bool> {
    let open = |path: &Path| match fs_err::File::open(path) {
        Err(unreadable) if unreadable.kind() == ErrorKind::PermissionDenied => Ok(None),
        file => file.map(|file| Some(BufReader::new(file).bytes())),
    };
    let Some((staged, current)) = open(staged)?.zip(open(current)?) else { return Ok(false) };
    let mut pairs = iter::zip(staged, current).map(|(left, right)| Ok::<_, io::Error>(left? == right?));
    Ok(pairs.find(|is_same| !matches!(is_same, Ok(true))).transpose()?.is_none())
}

fn preserve_owner(destination: &Path, metadata: &Metadata) -> io::Result<()> {
    chown(destination, Some(metadata.uid()), Some(metadata.gid())).or_else(|error| (error.kind() == ErrorKind::PermissionDenied).ok_or(error))
}

// --- [FILES]

pub fn replace(file: &Path, mode: Option<u32>, mut source: impl Read) -> io::Result<()> {
    let file = prepare_parent(file)?;
    let former = existing(fs_err::symlink_metadata(&file))?;
    let mode = mode.or_else(|| former.as_ref().filter(|former| former.is_file()).map(Metadata::mode));
    let mut staged = Builder::new().permissions(Permissions::from_mode(mode.map_or(0o666, |_| 0o600))).tempfile_in(parent(&file)).map_err(replacement_error(&file))?;
    io::copy(&mut source, &mut staged).map_err(replacement_error(&file))?;
    former.map_or(Ok(()), |former| preserve_owner(staged.path(), &former))?;
    commit(staged, &file, mode)
}

pub(super) fn commit(staged: NamedTempFile, file: &Path, mode: Option<u32>) -> io::Result<()> {
    let temporary = staged.as_file();
    let permitted = mode.map_or(Ok(()), |mode| temporary.set_permissions(Permissions::from_mode(mode & 0o7777)));
    permitted.and_then(|()| temporary.sync_all()).and_then(|()| staged.persist(file).map_err(io::Error::from)).map_err(replacement_error(file))?;
    sync(parent(file))
}

// --- [BATCHES]

pub fn place(files: impl IntoIterator<Item = (impl Into<PathBuf>, Content)>) -> io::Result<BTreeSet<PathBuf>> {
    let batch = Batch::new(files)?;
    let name = format!(".{:016x}", RandomState::new().hash_one(()));
    let outermost = batch.steps.iter().enumerate().filter(|(_, step)| step.outer.is_none());
    let staged = outermost.map(|(index, Step { path, content, .. })| Staged { path, content, temporary: path.with_file_name(format!("{name}.{index}")) }).collect::<Vec<_>>();
    let temporaries = staged.iter().map(|entry| entry.temporary.clone()).collect::<BTreeSet<_>>();
    let mut cleanup = DropGuard::new(temporaries, |paths| paths.iter().for_each(|path| drop(clear(path))));
    batch.steps.iter().try_for_each(|step| staged.iter().filter(|entry| entry.path == step.outermost()).try_for_each(|entry| entry.write(step, &name)))?;
    let changes = staged.iter().filter_map(|entry| Some(entry.action().transpose()?.map(|action| (entry, action)))).collect::<io::Result<Vec<_>>>()?;
    changes.chunk_by(|(left, _), (right, _)| parent(left.path) == parent(right.path)).try_for_each(|folder| {
        folder.iter().try_for_each(|(entry, action)| entry.commit(*action, &mut cleanup))?;
        folder.first().map_or(Ok(()), |(entry, _)| existing(sync(parent(entry.path))).map(drop))
    })?;
    staged.iter().map(|entry| clear(&entry.temporary)).fold(Ok(()), Result::and)?;
    let changed = changes.into_iter().map(|(entry, _)| entry.path.to_owned()).collect();
    Ok(batch.placements(&changed))
}

fn exchange(staged: &Path, path: &Path) -> io::Result<()> { renameat_with(CWD, staged, CWD, path, RenameFlags::EXCHANGE).map_err(replacement_error(path)) }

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
        kind if kind.is_file() => match fs_err::hard_link(source, destination) {
            Ok(()) => sync(destination),
            Err(_) => fs_err::copy(source, destination).and_then(|_| finish()),
        },
        _ if fs_err::hard_link(source, destination).is_ok() => Ok(()),
        kind if kind.is_symlink() => symlink(fs_err::read_link(source)?, destination),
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

pub fn rename(from: &Path, to: &Path, occupied: Occupied) -> io::Result<()> { sync_folder(from).and_then(|()| move_synced(from, to, occupied)) }

pub(super) fn move_synced(from: &Path, to: &Path, occupied: Occupied) -> io::Result<()> {
    let (from, to) = (path::absolute(from)?, prepare_parent(to)?);
    match (occupied, existing(fs_err::symlink_metadata(&to))?) {
        (Occupied::Refuse, Some(_)) => Err(ErrorKind::AlreadyExists).map_err(replacement_error(&to)),
        (Occupied::Exchange, Some(_)) => exchange(&from, &to),
        (Occupied::Refuse | Occupied::Exchange, None) => fs_err::rename(&from, &to).map_err(|refused| match refused.kind() {
            ErrorKind::DirectoryNotEmpty => io::Error::new(ErrorKind::AlreadyExists, refused),
            _ => refused,
        }),
    }?;
    sync(parent(&to)).and_then(|()| sync(parent(&from)))
}

pub(super) fn sync_folder(folder: &Path) -> io::Result<()> {
    let sync_entry = |entry: io::Result<fs_err::DirEntry>| {
        let entry = entry?;
        match entry.file_type()? {
            kind if kind.is_dir() => sync_folder(&entry.path()),
            kind if kind.is_file() => sync(&entry.path()),
            _ => Ok(()),
        }
    };
    fs_err::read_dir(folder)?.try_for_each(sync_entry)?;
    sync(folder)
}

pub(super) fn prepare_parent(file: &Path) -> io::Result<PathBuf> {
    let file = path::absolute(file)?;
    create_folder(parent(&file)).map(|()| file)
}

pub(super) fn sync(path: &Path) -> io::Result<()> { fs_err::File::open(path)?.sync_all() }

pub(super) fn parent(path: &Path) -> &Path { path.parent().unwrap_or(path) }
