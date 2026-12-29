use core::sync::atomic::AtomicBool;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::diff::tree;
use gix::filter::plumbing::{Pipeline, pipeline};
use gix::hash::Kind;
use gix::index::State;
use gix::index::entry::{Flags, Mode, Stat};
use gix::object::tree::{EntryKind, EntryMode};
use gix::prelude::{Find, FindExt};
use gix::progress::Discard;
use gix::traverse::tree::depthfirst;
use gix::traverse::tree::recorder::Entry;
use gix::validate::path::component;
use gix::worktree::state::checkout;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use itertools::Itertools;
use tempfile::TempDir;
use zirbana_filesystem::existing;

use crate::source::{Refusal, SourceError, Unavailable, blocking};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct File {
    pub(super) kind: EntryKind,
    pub(super) id: ObjectId,
}

impl File {
    pub(super) fn indexed(entry: &gix::index::Entry) -> Option<Self> { entry.mode.to_tree_entry_mode().map(|mode| Self { kind: mode.kind(), id: entry.id }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Created,
    Modified,
    Removed,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub(super) tree: ObjectId,
    pub(super) store: Store,
}

impl Snapshot {
    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.tree }

    #[must_use]
    pub fn repository(&self) -> &Path { self.store.folder.path() }

    pub(crate) async fn open<T: Send + 'static>(&self, work: impl FnOnce(Repository, ObjectId) -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> {
        let Self { tree, store } = self.clone();
        blocking(move || work(store.repository(), tree)).await
    }

    pub(super) async fn changes(&self, earlier: &Self) -> Result<BTreeMap<BString, (Edit, File)>, SourceError> {
        let earlier = earlier.clone();
        self.open(move |repository, tree| difference(&Stores([&repository, &earlier.store.repository()]), earlier.tree, tree)).await
    }

    pub(crate) async fn derive(&self, work: impl FnOnce(&Repository, ObjectId) -> Result<ObjectId, SourceError> + Send + 'static) -> Result<Self, SourceError> {
        let derived = self.open(move |repository, tree| work(&repository, tree));
        Ok(Self { tree: derived.await?, ..self.clone() })
    }

    pub(crate) async fn with_files(self, files: BTreeMap<String, Vec<u8>>) -> Result<Self, SourceError> {
        if files.is_empty() {
            return Ok(self);
        }
        let written = self.open(|repository, tree| {
            let mut editor = repository.edit_tree(tree)?;
            files.into_iter().try_for_each(|(path, bytes)| editor.upsert(path, EntryKind::Blob, repository.write_blob(bytes)?).map(drop).map_err(SourceError::from))?;
            Ok(editor.write()?.detach())
        });
        Ok(Self { tree: written.await?, ..self })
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
        let creation = gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() };
        let git = ThreadSafeRepository::init_opts(folder.path(), gix::create::Kind::Bare, creation, options())?;
        Ok(Self { git: Arc::new(git), folder: Arc::new(folder) })
    }

    pub(super) fn repository(&self) -> Repository { self.git.to_thread_local() }

    pub(super) fn link(self, databases: impl IntoIterator<Item = PathBuf>) -> Result<Self, SourceError> {
        let alternates = self.folder.path().join("objects/info/alternates");
        let linked = existing(fs_err::read(&alternates))?.unwrap_or_default();
        let lines = databases.into_iter().map(|folder| Ok([gix::quote::ansi_c::quote(fs_err::canonicalize(folder)?.as_os_str().as_bytes().as_bstr()).as_bytes(), b"\n"].concat()));
        let added = lines.filter_ok(|line| linked.lines_with_terminator().all(|known| known != line.as_slice())).collect::<io::Result<Vec<_>>>()?;
        fs_err::OpenOptions::new().create(true).append(true).open(&alternates)?.write_all(&added.concat())?;
        Ok(Self { git: Arc::new(ThreadSafeRepository::open_opts(self.folder.path(), options())?), ..self })
    }
}

struct Stores<'capture>([&'capture Repository; 2]);

impl Find for Stores<'_> {
    fn try_find<'data>(&self, id: &gix::oid, buffer: &'data mut Vec<u8>) -> gix::Result<Option<gix::objs::Data<'data>>> {
        self.0.into_iter().find(|repository| repository.has_object(id)).map_or(Ok(None), |repository| Find::try_find(repository, id, buffer))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn options() -> gix::open::Options { gix::open::Options::default().config_overrides(["core.looseCompression=0"]) }

// --- [TREES]

pub(crate) fn entries(repository: &Repository, tree: ObjectId) -> Result<Vec<Entry>, SourceError> {
    let mut seen = gix::traverse::tree::Recorder::default();
    depthfirst(tree, depthfirst::State::default(), repository, &mut seen)?;
    Ok(seen.records)
}

pub(crate) fn permissions(kind: EntryKind) -> u32 { u32::from(EntryMode::from(kind).value()) & 0o777 }

pub(super) fn find(repository: &Repository, tree: ObjectId, path: &Path) -> Result<Option<File>, SourceError> {
    if path.as_os_str().is_empty() {
        return Ok(Some(File { kind: EntryKind::Tree, id: tree }));
    }
    Ok(repository.find_tree(tree)?.lookup_entry_by_path(path)?.map(|entry| File { kind: entry.mode().kind(), id: entry.object_id() }))
}

pub(super) fn difference(objects: &impl Find, from: ObjectId, to: ObjectId) -> Result<BTreeMap<BString, (Edit, File)>, SourceError> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut seen = tree::Recorder::default();
    tree(objects.find_tree_iter(&from, &mut before)?, objects.find_tree_iter(&to, &mut after)?, tree::State::default(), objects, &mut seen).map_err(gix::Error::from_error)?;
    let changes = seen.records.into_iter().map(|change| match change {
        tree::recorder::Change::Addition { entry_mode, oid, path, .. } => (path, (Edit::Created, File { kind: entry_mode.kind(), id: oid })),
        tree::recorder::Change::Modification { entry_mode, oid, path, .. } => (path, (Edit::Modified, File { kind: entry_mode.kind(), id: oid })),
        tree::recorder::Change::Deletion { entry_mode, oid, path, .. } => (path, (Edit::Removed, File { kind: entry_mode.kind(), id: oid })),
    });
    Ok(changes.filter(|(_, (_, file))| file.kind != EntryKind::Tree).collect())
}

pub(super) fn edit_tree<'path>(repository: &Repository, tree: ObjectId, edits: impl IntoIterator<Item = (&'path BStr, Option<File>)>) -> Result<ObjectId, SourceError> {
    let mut editor = repository.edit_tree(tree)?.detach();
    edits.into_iter().try_for_each(|(path, file)| match file {
        Some(File { kind, id }) => editor.upsert(path.split_str("/"), kind, id).map(drop),
        None if path.is_empty() => repository.edit_tree(ObjectId::empty_tree(repository.object_hash())).map(|empty| editor = empty.detach()),
        None => editor.remove(path.split_str("/")).map(drop),
    })?;
    Ok(editor.write(|written| repository.write_object(written).map(gix::Id::detach))?)
}

// --- [INDEXES]

pub(super) fn reindex(repository: &Repository, index: &State, from: ObjectId, to: ObjectId) -> Result<State, SourceError> {
    let changes = difference(repository, from, to)?;
    let mut index = index.clone();
    index.remove_entries(|_, path, _| changes.contains_key(path));
    let files = changes.iter().filter(|(_, (edit, _))| *edit != Edit::Removed);
    files.for_each(|(path, (_, file))| index.dangerously_push_entry(Stat::default(), file.id, Flags::empty(), Mode::from(EntryMode::from(file.kind)), path.as_bstr()));
    index.sort_entries();
    Ok(index)
}

pub(super) fn populate(repository: &Repository, index: &mut State, path: &Path) -> Result<impl Iterator<Item = (BString, Unavailable)> + use<>, SourceError> {
    let options = checkout::Options {
        validate: component::Options { protect_windows: false, ..component::Options::default() },
        destination_is_initially_empty: true,
        keep_going: true,
        ..checkout::Options::new(Pipeline::new(gix::command::Context::default(), repository.object_hash(), pipeline::Options::default()))
    };
    let result = checkout(index, path, repository.objects.clone().into_arc()?, &Discard, &Discard, &AtomicBool::new(false), options)?;
    let unread = result.errors.into_iter().map(|error| error.path).chain(result.collisions.into_iter().map(|collision| collision.path));
    Ok(unread.chain(result.delayed_paths_unprocessed).map(|name| (name, Refusal::Unreadable.into())))
}
