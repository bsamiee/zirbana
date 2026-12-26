// --- [MODULES] -------------------------------------------------------------------------

mod git;
mod jujutsu;

use core::sync::atomic::AtomicBool;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::bstr::{BString, ByteSlice};
use gix::filter::plumbing::{Pipeline, pipeline};
use gix::hash::Kind;
use gix::index::entry::{Flags, Mode};
use gix::index::{File, State};
use gix::object::tree::EntryKind;
use gix::prelude::Write;
use gix::progress::Discard;
use gix::traverse::tree::Recorder;
use gix::traverse::tree::recorder::Entry;
use gix::validate::path::component;
use gix::worktree::state::checkout;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use itertools::Itertools;
use nonempty_collections::NEVec;
use tar::{EntryType, Header};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_registry::layout::{Files, Layer};
use zirbana_terminal::process::CommandError;

use crate::ecosystems::{Ecosystem, is_manifest, within};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("is absent from the captured source")]
    Absent,
    #[error("has content that this partial clone has not fetched")]
    Unfetched,
    #[error("holds a Git LFS pointer in place of the file")]
    LfsPointer,
    #[error("is a nested repository with uncommitted work, which its commit leaves out")]
    DirtySubmodule,
    #[error("is a submodule with no checkout of its commit to read")]
    Uninitialized,
    #[error("has an unresolved merge conflict")]
    Unmerged,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SourceError {
    #[error("{}", paths.iter().format_with("; ", |(path, reason), write| write(&format_args!("`{path}` {reason}"))))]
    Refused { paths: NEVec<(BString, Refusal)> },
    #[error("`{}` is no UTF-8 path, which BuildKit requires", path.display())]
    NonUtf8 { path: PathBuf },
    #[error("the source holds tree {found}, where its image definition states {expected}")]
    Changed { expected: ObjectId, found: ObjectId },
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    tree: ObjectId,
    git: ThreadSafeRepository,
    storage: Arc<TempDir>,
}

impl Snapshot {
    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.tree }

    #[must_use]
    pub fn repository(&self) -> &Path { self.storage.path() }

    pub(crate) async fn open<T: Send + 'static>(&self, work: impl FnOnce(Repository, ObjectId) -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> {
        let snapshot = self.clone();
        blocking(move || work(snapshot.git.to_thread_local(), snapshot.tree)).await
    }

    pub(crate) async fn with_files(self, files: BTreeMap<String, Vec<u8>>) -> Result<Self, SourceError> {
        let written = self.open(|repository, tree| {
            let mut editor = repository.edit_tree(tree)?;
            files.into_iter().try_for_each(|(path, bytes)| editor.upsert(path, EntryKind::Blob, repository.write_blob(bytes)?).map(drop).map_err(SourceError::from))?;
            Ok(editor.write()?.detach())
        });
        Ok(Self { tree: written.await?, ..self })
    }

    pub(crate) fn pack(&self, layer: &mut Layer<'_>) -> Result<(), SourceError> {
        let repository = self.git.to_thread_local();
        for Entry { mode, filepath, oid } in entries(&repository, self.tree)?.into_iter().filter(|entry| !entry.mode.is_tree()) {
            let (mut header, bytes) = (Header::new_gnu(), repository.find_blob(oid)?.take_data());
            header.set_mode(permissions(mode.kind()));
            let content = if mode.is_link() {
                header.set_entry_type(EntryType::Symlink);
                layer.append_pax_extensions([("linkpath", bytes.as_slice())])?;
                [].as_slice()
            } else {
                bytes.as_slice()
            };
            header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
            layer.append_data(&mut header, path_from_bytes(&filepath), content)?;
        }
        Ok(())
    }

    pub(crate) fn unpack(files: &mut Files, expected: ObjectId) -> Result<Self, SourceError> {
        let (storage, git) = bare(expected.kind())?;
        let repository = git.to_thread_local();
        let mut editor = repository.edit_tree(ObjectId::empty_tree(expected.kind()))?;
        for entry in files.entries()? {
            let mut entry = entry?;
            let path = BString::from(entry.path_bytes().into_owned());
            let (kind, object) = if entry.header().entry_type().is_symlink() {
                (EntryKind::Link, repository.write_blob(entry.link_name_bytes().unwrap_or_default())?.detach())
            } else {
                let kind = if entry.header().mode()? & 0o100 == 0 { EntryKind::Blob } else { EntryKind::BlobExecutable };
                (kind, repository.objects.write_stream(gix::objs::Kind::Blob, entry.size(), &mut entry)?)
            };
            editor.upsert(path, kind, object)?;
        }
        let found = editor.write()?.detach();
        if found == expected { Ok(Self { tree: found, git, storage: Arc::new(storage) }) } else { Err(SourceError::Changed { expected, found }) }
    }
}

#[derive(derive_more::Debug)]
pub struct WorkingTree {
    source: Snapshot,
    #[debug(skip)]
    files: Arc<File>,
    refusals: Vec<(BString, Refusal)>,
    manifests: OnceCell<BTreeMap<String, Vec<u8>>>,
}

impl WorkingTree {
    pub async fn read(folder: &Path) -> Result<Self, SourceError> {
        let folder = fs_err::tokio::canonicalize(folder).await?;
        let checkout = jujutsu::checkout(&folder).await?;
        blocking(move || checkout.map_or_else(|| git::checkout(&folder), Ok)?.capture(&folder)).await
    }

    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.source.tree }

    pub async fn manifests(&self) -> Result<&BTreeMap<String, Vec<u8>>, SourceError> {
        let reading = || {
            let files = Arc::clone(&self.files);
            self.source.open(move |repository, _| {
                let held = files.entries().iter().filter(|entry| !entry.mode.is_submodule()).filter_map(|entry| {
                    let path = entry.path(&files).to_str().ok()?;
                    let bytes = match (is_manifest(Path::new(path)), entry.mode) {
                        (true, Mode::SYMLINK) => return None,
                        (true, _) => repository.try_find_object(entry.id).transpose().map(|held| held.map(|blob| blob.detach().data)),
                        (false, _) => Some(Ok(Vec::new())),
                    };
                    let unfetched = || SourceError::Refused { paths: NEVec::new((path.into(), Refusal::Unfetched)) };
                    Some(bytes.ok_or_else(unfetched).and_then(|bytes| Ok((path.to_owned(), bytes?))))
                });
                held.collect()
            })
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn checkout(&self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        let folders = self.resolve_paths(projects.iter().map(|project| project.folder().to_owned()))?;
        let files = Arc::clone(&self.files);
        self.source
            .open(move |repository, _| {
                let (view, mut index) = (tempfile::tempdir()?, State::clone(&files));
                let is_wanted = |path: &Path, mode: Mode| {
                    !projects.is_empty() && (mode == Mode::SYMLINK || folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.is_compiler_input(path)))
                };
                for (entry, _) in index.entries_mut_with_paths().filter(|(entry, path)| !is_wanted(path_from_bytes(path), entry.mode)) {
                    entry.flags.insert(Flags::SKIP_WORKTREE);
                }
                let options = checkout::Options {
                    validate: component::Options { protect_windows: false, ..component::Options::default() },
                    destination_is_initially_empty: true,
                    ..checkout::Options::new(Pipeline::new(gix::command::Context::default(), repository.object_hash(), pipeline::Options::default()))
                };
                checkout(&mut index, view.path(), repository.objects.into_arc()?, &Discard, &Discard, &AtomicBool::new(false), options)?;
                Ok(view)
            })
            .await
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let inputs = self.resolve_paths(inputs)?;
        let selecting = self.source.open(move |repository, tree| {
            if inputs.contains(Path::new("")) {
                return Ok(tree);
            }
            let source = repository.find_tree(tree)?;
            let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
            let mut absent = Vec::new();
            for path in inputs {
                match source.lookup_entry_by_path(&path)? {
                    Some(entry) => drop(selected.upsert(path_bytes(&path), entry.mode().kind(), entry.object_id())?),
                    None => absent.push((path_bytes(&path), Refusal::Absent)),
                }
            }
            refuse(absent)?;
            Ok(selected.write()?.detach())
        });
        Ok(Snapshot { tree: selecting.await?, ..self.source.clone() })
    }

    fn resolve_paths(&self, paths: impl IntoIterator<Item = PathBuf>) -> Result<BTreeSet<PathBuf>, SourceError> {
        let inputs = paths.into_iter().map(|path| within(&path).unwrap_or(path)).collect::<BTreeSet<_>>();
        let is_read = |path: &Path| inputs.iter().any(|input| path.starts_with(input) || input.starts_with(path));
        refuse(self.refusals.iter().filter(|(path, _)| is_read(path_from_bytes(path))).cloned().collect())?;
        Ok(inputs)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn bare(hash: Kind) -> Result<(TempDir, ThreadSafeRepository), SourceError> {
    let storage = tempfile::tempdir()?;
    let creation = gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() };
    let repository = ThreadSafeRepository::init_opts(storage.path(), gix::create::Kind::Bare, creation, options())?;
    Ok((storage, repository))
}

fn options() -> gix::open::Options { gix::open::Options::default().config_overrides(["core.looseCompression=0"]) }

pub(crate) fn entries(repository: &Repository, tree: ObjectId) -> Result<Vec<Entry>, SourceError> {
    let mut seen = Recorder::default();
    repository.find_tree(tree)?.traverse().depthfirst(&mut seen)?;
    Ok(seen.records)
}

pub(crate) fn permissions(kind: EntryKind) -> u32 { if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 } }

fn refuse(paths: Vec<(BString, Refusal)>) -> Result<(), SourceError> { NEVec::try_from_vec(paths).map_or(Ok(()), |paths| Err(SourceError::Refused { paths })) }

fn path_from_bytes(path: &[u8]) -> &Path { Path::new(OsStr::from_bytes(path)) }

fn path_bytes(path: &Path) -> BString { BString::from(path.as_os_str().as_bytes()) }

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> { task::spawn_blocking(work).await.map_err(io::Error::from)? }
