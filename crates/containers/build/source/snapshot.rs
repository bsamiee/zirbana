use core::sync::atomic::AtomicBool;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::bstr::ByteSlice;
use gix::diff::tree;
use gix::diff::tree::recorder::Change;
use gix::filter::plumbing::{Pipeline, pipeline};
use gix::hash::Kind;
use gix::index::State;
use gix::index::entry::{Flags, Mode, Stage, Stat};
use gix::object::tree::{EntryKind, EntryMode};
use gix::prelude::FindExt;
use gix::progress::Discard;
use gix::traverse::tree::depthfirst;
use gix::traverse::tree::recorder::Entry;
use gix::validate::path::component;
use gix::worktree::state::checkout;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use tempfile::TempDir;
use tokio::task;
use zirbana_filesystem::existing;

use crate::source::refusals::{Refusal, SourceError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct File {
    pub(crate) kind: EntryKind,
    pub(crate) id: ObjectId,
}

impl File {
    pub(super) fn indexed(entry: &gix::index::Entry) -> Option<Self> { entry.mode.to_tree_entry_mode().map(|mode| Self { kind: mode.kind(), id: entry.id }) }
}

#[serde_as]
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct Snapshot {
    #[serde_as(as = "DisplayFromStr")]
    pub(super) tree: ObjectId,
    #[serde(skip)]
    pub(super) store: Store,
}

impl Snapshot {
    pub const fn tree(&self) -> ObjectId { self.tree }

    pub fn repository(&self) -> &Path { self.store.folder.path() }

    pub(crate) fn at(&self, tree: ObjectId) -> Self { Self { tree, store: self.store.clone() } }

    pub(crate) async fn open<T: Send + 'static>(&self, work: impl FnOnce(Repository, ObjectId) -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> {
        let Self { tree, store } = self.clone();
        blocking(move || work(store.repository(), tree)).await
    }

    pub(crate) async fn derive(&self, work: impl FnOnce(&Repository, ObjectId) -> Result<ObjectId, SourceError> + Send + 'static) -> Result<Self, SourceError> {
        self.open(move |repository, tree| work(&repository, tree)).await.map(|tree| self.at(tree))
    }

    pub(crate) async fn with_files(&self, files: BTreeMap<String, Vec<u8>>) -> Result<Self, SourceError> {
        let writing = self.derive(move |repository, tree| {
            let written = files.into_iter().map(|(path, bytes)| Ok((path, Some(File { kind: EntryKind::Blob, id: repository.write_blob(bytes)?.detach() }))));
            edit_tree(repository, tree, written.collect::<Result<Vec<_>, SourceError>>()?)
        });
        writing.await
    }
}

#[derive(Debug, Clone)]
pub(super) struct Store {
    git: Arc<ThreadSafeRepository>,
    folder: Arc<TempDir>,
}

impl Store {
    pub(super) fn create(hash: Kind) -> Result<Self, SourceError> {
        let folder = tempfile::tempdir()?;
        let git = initialize(folder.path(), gix::create::Kind::Bare, hash)?;
        Ok(Self { git: Arc::new(git), folder: Arc::new(folder) })
    }

    pub(super) fn repository(&self) -> Repository { self.git.to_thread_local() }

    pub(super) fn attach(&self, mut checkout: Repository) -> Repository {
        checkout.objects = self.repository().objects;
        checkout
    }

    pub(super) fn link(&mut self, database: &Path) -> Result<(), SourceError> {
        let (own, database) = (fs_err::canonicalize(self.folder.path().join("objects"))?, fs_err::canonicalize(database)?);
        let alternates = own.join("info/alternates");
        let line = [gix::quote::ansi_c::quote(database.as_os_str().as_bytes().as_bstr()).as_bytes(), b"\n"].concat();
        let linked = existing(fs_err::read(&alternates))?.unwrap_or_default();
        if database != own && linked.lines_with_terminator().all(|known| known != line.as_slice()) {
            fs_err::OpenOptions::new().create(true).append(true).open(&alternates)?.write_all(&line)?;
        }
        self.git = Arc::new(ThreadSafeRepository::open_opts(self.folder.path(), options())?);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> { task::spawn_blocking(work).await.map_err(io::Error::from)? }

pub(crate) fn path_from_bytes(path: &[u8]) -> &Path { Path::new(OsStr::from_bytes(path)) }

// --- [REPOSITORIES]

pub(super) fn initialize(folder: &Path, kind: gix::create::Kind, hash: Kind) -> Result<ThreadSafeRepository, SourceError> {
    Ok(ThreadSafeRepository::init_opts(folder, kind, gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() }, options())?)
}

fn options() -> gix::open::Options { gix::open::Options::default().config_overrides(["core.looseCompression=0"]) }

// --- [TREES]

pub(crate) fn entries(repository: &Repository, tree: ObjectId) -> Result<Vec<Entry>, SourceError> {
    let mut recorder = gix::traverse::tree::Recorder::default();
    depthfirst(tree, depthfirst::State::default(), repository, &mut recorder)?;
    Ok(recorder.records)
}

pub(crate) fn permissions(kind: EntryKind) -> u32 { u32::from(EntryMode::from(kind).value()) & 0o777 }

pub(crate) fn find(repository: &Repository, tree: ObjectId, path: &Path) -> Result<Option<File>, SourceError> {
    if path.as_os_str().is_empty() {
        return Ok(Some(File { kind: EntryKind::Tree, id: tree }));
    }
    Ok(repository.find_tree(tree)?.lookup_entry_by_path(path)?.map(|entry| File { kind: entry.mode().kind(), id: entry.object_id() }))
}

pub(super) fn difference(repository: &Repository, from: ObjectId, to: ObjectId) -> Result<BTreeMap<PathBuf, Option<File>>, SourceError> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut recorder = tree::Recorder::default();
    tree(repository.find_tree_iter(&from, &mut before)?, repository.find_tree_iter(&to, &mut after)?, tree::State::default(), repository, &mut recorder).map_err(gix::Error::from_error)?;
    let changes = recorder.records.into_iter().filter_map(|change| {
        let (mode, path, file) = match change {
            Change::Addition { entry_mode, oid, path, .. } | Change::Modification { entry_mode, oid, path, .. } => (entry_mode, path, Some(File { kind: entry_mode.kind(), id: oid })),
            Change::Deletion { entry_mode, path, .. } => (entry_mode, path, None),
        };
        (!mode.is_tree()).then(|| (path_from_bytes(&path).to_owned(), file))
    });
    Ok(changes.collect())
}

pub(crate) fn edit_tree(repository: &Repository, tree: ObjectId, edits: impl IntoIterator<Item = (impl AsRef<Path>, Option<File>)>) -> Result<ObjectId, SourceError> {
    let mut editor = repository.edit_tree(tree)?.detach();
    edits.into_iter().try_for_each(|(path, file)| {
        let path = path.as_ref();
        match file {
            root if path.as_os_str().is_empty() => {
                let root = root.map_or_else(|| ObjectId::empty_tree(repository.object_hash()), |root| root.id);
                repository.edit_tree(root).map(|root| editor = root.detach())
            }
            Some(File { kind, id }) => editor.upsert(path.iter().map(OsStr::as_bytes), kind, id).map(drop),
            None => editor.remove(path.iter().map(OsStr::as_bytes)).map(drop),
        }
    })?;
    Ok(editor.write(|written| repository.write_object(written).map(gix::Id::detach))?)
}

pub(crate) fn select(repository: &Repository, tree: ObjectId, is_selected: impl Fn(&Path) -> bool) -> Result<ObjectId, SourceError> {
    let entries = entries(repository, tree)?;
    let files = entries.iter().filter(|entry| entry.mode.is_no_tree()).map(|entry| (path_from_bytes(&entry.filepath), Some(File { kind: entry.mode.kind(), id: entry.oid })));
    edit_tree(repository, ObjectId::empty_tree(repository.object_hash()), files.filter(|(path, _)| is_selected(path)))
}

// --- [INDEXES]

pub(super) fn index_tree(repository: &Repository, index: &State) -> Result<ObjectId, SourceError> {
    if let Some(cached) = index.tree().filter(|cached| cached.num_entries.is_some()) {
        return Ok(cached.id);
    }
    let staged = index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
    let files = staged.filter_map(|entry| Some((path_from_bytes(entry.path(index)), Some(File::indexed(entry)?))));
    edit_tree(repository, ObjectId::empty_tree(repository.object_hash()), files)
}

pub(super) fn populate<'files>(repository: &Repository, files: impl IntoIterator<Item = (&'files PathBuf, &'files File)>, folder: &Path) -> Result<(State, BTreeMap<PathBuf, Refusal>), SourceError> {
    let mut index = State::new(repository.object_hash());
    files.into_iter().for_each(|(path, File { kind, id })| {
        index.dangerously_push_entry(Stat::default(), *id, Flags::empty(), Mode::from(EntryMode::from(*kind)), path.as_os_str().as_bytes().as_bstr());
    });
    index.sort_entries();
    let options = checkout::Options {
        validate: component::Options { protect_windows: false, ..component::Options::default() },
        destination_is_initially_empty: true,
        keep_going: true,
        ..checkout::Options::new(Pipeline::new(gix::command::Context::default(), repository.object_hash(), pipeline::Options::default()))
    };
    let outcome = checkout(&mut index, folder, repository.objects.clone().into_arc()?, &Discard, &Discard, &AtomicBool::new(false), options)?;
    let unwritten = outcome.errors.into_iter().map(|error| error.path).chain(outcome.collisions.into_iter().map(|collision| collision.path));
    let refusals = unwritten.chain(outcome.delayed_paths_unprocessed).map(|path| (path_from_bytes(&path).to_owned(), Refusal::Unreadable));
    Ok((index, refusals.collect()))
}
