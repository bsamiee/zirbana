mod git;
mod jujutsu;

use core::sync::atomic::AtomicBool;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

use gix::bstr::{BStr, BString, ByteSlice};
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
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use tar::{EntryType, Header};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_registry::layout::{Files, Layer};

use self::jujutsu::WorkingCopy;
use crate::ecosystems::{Ecosystem, is_manifest, rust, within};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("is outside the source tree")]
    Outside,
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
    #[error("is unmerged in the Git index")]
    Unmerged,
    #[error("is conflicted in Jujutsu's working-copy commit")]
    Conflicted,
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("{}", paths.iter().format_with("; ", |(path, reason), write| write(&format_args!("`{path}` {reason}"))))]
    Refused { paths: NEVec<(BString, Refusal)> },
    #[error("`{}` is no UTF-8 path, which BuildKit requires", path.display())]
    NonUtf8 { path: PathBuf },
    #[error("the source holds tree {found}, where its image definition states {expected}")]
    Changed { expected: ObjectId, found: ObjectId },
    #[error("`{command}` could not run")]
    Start { command: String, source: io::Error },
    #[error("`{command}` ended with {status}: {stderr}")]
    Ended { command: String, status: ExitStatus, stderr: String },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    tree: ObjectId,
    git: Arc<ThreadSafeRepository>,
    storage: Arc<TempDir>,
}

impl Snapshot {
    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.tree }

    #[must_use]
    pub fn repository(&self) -> &Path { self.storage.path() }

    fn local(&self) -> Repository { self.git.to_thread_local() }

    pub(crate) async fn open<T: Send + 'static>(&self, work: impl FnOnce(Repository, ObjectId) -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> {
        let snapshot = self.clone();
        blocking(move || work(snapshot.local(), snapshot.tree())).await
    }

    pub(crate) async fn with(self, files: BTreeMap<String, Vec<u8>>) -> Result<Self, SourceError> {
        let written = self.open(|repository, tree| {
            let mut editor = repository.edit_tree(tree)?;
            files.into_iter().try_for_each(|(path, bytes)| editor.upsert(path, EntryKind::Blob, repository.write_blob(bytes)?).map(drop).map_err(SourceError::from))?;
            Ok(editor.write()?.detach())
        });
        Ok(Self { tree: written.await?, ..self })
    }

    pub(crate) fn pack(&self, layer: &mut Layer<'_>) -> Result<(), SourceError> {
        let repository = self.local();
        for Entry { mode, filepath, oid } in entries(&repository, self.tree)? {
            let (path, kind, mut header) = (located(&filepath), mode.kind(), Header::new_gnu());
            header.set_mode(permissions(kind));
            header.set_size(0);
            match kind {
                EntryKind::Blob | EntryKind::BlobExecutable => {
                    let bytes = content(&repository, filepath.as_bstr(), oid)?;
                    header.set_size(u64::try_from(bytes.len()).map_err(io::Error::other)?);
                    layer.append_data(&mut header, path, bytes.as_slice())?;
                }
                EntryKind::Link => {
                    let target = content(&repository, filepath.as_bstr(), oid)?;
                    header.set_entry_type(EntryType::Symlink);
                    header.set_link_name_literal(&target).or_else(|_| layer.append_pax_extensions([("linkpath", target.as_slice())]))?;
                    layer.append_data(&mut header, path, io::empty())?;
                }
                EntryKind::Tree if oid.is_empty_tree() => {
                    header.set_entry_type(EntryType::Directory);
                    layer.append_data(&mut header, path, io::empty())?;
                }
                EntryKind::Tree | EntryKind::Commit => (),
            }
        }
        Ok(())
    }

    pub(crate) fn unpack(files: &mut Files, hash: Kind) -> Result<Self, SourceError> {
        let (storage, git) = bare(hash)?;
        let repository = git.to_thread_local();
        let mut editor = repository.edit_tree(ObjectId::empty_tree(hash))?;
        for entry in files.entries()? {
            let mut entry = entry?;
            let path = BString::from(entry.path_bytes().into_owned());
            let (kind, object) = match entry.header().entry_type() {
                EntryType::Symlink => (EntryKind::Link, repository.write_blob(entry.link_name_bytes().unwrap_or_default())?.detach()),
                EntryType::Directory => (EntryKind::Tree, ObjectId::empty_tree(hash)),
                _ => {
                    let kind = if entry.header().mode()? & 0o100 == 0 { EntryKind::Blob } else { EntryKind::BlobExecutable };
                    (kind, repository.objects.write_stream(gix::objs::Kind::Blob, entry.size(), &mut entry)?)
                }
            };
            editor.upsert(path, kind, object)?;
        }
        Ok(Self { tree: editor.write()?.detach(), git: Arc::new(git), storage: Arc::new(storage) })
    }
}

#[derive(derive_more::Debug)]
pub struct WorkingTree {
    source: Snapshot,
    #[debug(skip)]
    files: Arc<File>,
    refused: Vec<(BString, Refusal)>,
    manifests: OnceCell<BTreeMap<String, Vec<u8>>>,
}

struct Captured {
    storage: TempDir,
    tree: ObjectId,
    refused: Vec<(BString, Refusal)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl WorkingTree {
    pub async fn read(folder: &Path) -> Result<Self, SourceError> {
        let folder = fs_err::tokio::canonicalize(folder).await?;
        let jujutsu = jujutsu::working_copy(&folder).await?;
        blocking(move || {
            let Captured { storage, tree, refused } = jujutsu.map_or_else(|| git::capture(&folder), WorkingCopy::capture)?;
            let git = Arc::new(ThreadSafeRepository::open(storage.path())?);
            let files = git.to_thread_local().index_from_tree(&tree)?;
            let unread = files.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| (entry.path(&files).to_owned(), Refusal::Uninitialized));
            let refused = refused.into_iter().chain(unread).collect();
            Ok(Self { source: Snapshot { tree, git, storage: Arc::new(storage) }, files: Arc::new(files), refused, manifests: OnceCell::new() })
        })
        .await
    }

    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.source.tree }

    pub async fn manifests(&self) -> Result<&BTreeMap<String, Vec<u8>>, SourceError> {
        let reading = async || {
            let files = Arc::clone(&self.files);
            let reading = self.source.open(move |repository, _| {
                let held = files.entries().iter().filter(|entry| !entry.mode.is_submodule()).filter_map(|entry| {
                    let path = entry.path(&files);
                    let named = path.to_str().ok()?;
                    let bytes = match (is_manifest(Path::new(named)) && !rust::is_source(Path::new(named)), entry.mode) {
                        (true, Mode::SYMLINK) => None,
                        (true, _) => Some(content(&repository, path, entry.id)),
                        (false, _) => Some(Ok(Vec::new())),
                    };
                    Some(bytes?.map(|bytes| (named.to_owned(), bytes)))
                });
                held.collect()
            });
            reading.await
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn checkout(&self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        let folders = self.admit(projects.iter().map(|project| project.folder().to_owned()))?;
        let files = Arc::clone(&self.files);
        let writing = self.source.open(move |repository, _| {
            let (view, mut index) = (tempfile::tempdir()?, State::clone(&files));
            let is_wanted = |path: &Path, mode: Mode| {
                !projects.is_empty() && (mode == Mode::SYMLINK || folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.compiler_input(path)))
            };
            for (entry, _) in index.entries_mut_with_paths().filter(|(entry, path)| !is_wanted(located(path), entry.mode)) {
                entry.flags.insert(Flags::SKIP_WORKTREE);
            }
            let filters = Pipeline::new(gix::command::Context::default(), repository.object_hash(), pipeline::Options::default());
            let options = checkout::Options {
                fs: repository.filesystem_options()?,
                validate: component::Options { protect_windows: false, ..component::Options::default() },
                destination_is_initially_empty: true,
                ..checkout::Options::new(filters)
            };
            let objects = repository.objects.into_arc()?;
            let written = checkout(&mut index, view.path(), objects, &Discard, &Discard, &AtomicBool::new(false), options)?;
            for collision in written.collisions {
                tracing::warn!(path = %collision.path, "the file system holds another file under this name");
            }
            Ok(view)
        });
        writing.await
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let inputs = self.admit(inputs)?;
        let selecting = self.source.open(move |repository, tree| {
            if inputs.contains(Path::new("")) {
                return Ok(tree);
            }
            let source = repository.find_tree(tree)?;
            let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
            let mut absent = Vec::new();
            for path in inputs.iter().filter(|input| !input.ancestors().skip(1).any(|above| inputs.contains(above))) {
                match source.lookup_entry_by_path(path)? {
                    Some(entry) => drop(selected.upsert(named(path), entry.mode().kind(), entry.object_id())?),
                    None => absent.push((named(path), Refusal::Absent)),
                }
            }
            refuse(absent)?;
            Ok(selected.write()?.detach())
        });
        Ok(Snapshot { tree: selecting.await?, ..self.source.clone() })
    }

    fn admit(&self, paths: impl IntoIterator<Item = PathBuf>) -> Result<BTreeSet<PathBuf>, SourceError> {
        let (inputs, outside): (BTreeSet<_>, Vec<_>) = paths.into_iter().partition_map(|path| within(&path).map_or_else(|| Either::Right((named(&path), Refusal::Outside)), Either::Left));
        let reads = |path: &Path| inputs.iter().any(|input| path.starts_with(input) || input.starts_with(path));
        refuse(outside.into_iter().chain(self.refused.iter().filter(|(path, _)| reads(located(path))).cloned()).collect())?;
        Ok(inputs)
    }
}

// --- [REPOSITORY]

fn bare(hash: Kind) -> Result<(TempDir, ThreadSafeRepository), SourceError> {
    let storage = tempfile::tempdir()?;
    let options = gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() };
    let repository = ThreadSafeRepository::init(storage.path(), gix::create::Kind::Bare, options)?;
    Ok((storage, repository))
}

pub(crate) fn entries(repository: &Repository, tree: ObjectId) -> Result<Vec<Entry>, SourceError> {
    let mut seen = Recorder::default();
    repository.find_tree(tree)?.traverse().depthfirst(&mut seen)?;
    Ok(seen.records)
}

fn content(repository: &Repository, path: &BStr, object: ObjectId) -> Result<Vec<u8>, SourceError> {
    let held = repository.try_find_object(object)?.map(|held| held.detach().data);
    held.ok_or_else(|| SourceError::Refused { paths: NEVec::new((path.to_owned(), Refusal::Unfetched)) })
}

pub(crate) fn permissions(kind: EntryKind) -> u32 { if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 } }

fn refuse(paths: Vec<(BString, Refusal)>) -> Result<(), SourceError> { NEVec::try_from_vec(paths).map_or(Ok(()), |paths| Err(SourceError::Refused { paths })) }

fn located(path: &[u8]) -> &Path { Path::new(OsStr::from_bytes(path)) }

fn named(path: &Path) -> BString { BString::from(path.as_os_str().as_bytes()) }

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> { task::spawn_blocking(work).await.map_err(io::Error::from)? }
