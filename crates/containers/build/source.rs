// --- [MODULES] -------------------------------------------------------------------------

mod dockerfile;
mod git;
mod jujutsu;

use core::sync::atomic::AtomicBool;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, Read};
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
use serde::{Deserialize, Serialize};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_terminal::process::CommandError;

use crate::ecosystems::discovery::{self, Candidate};
use crate::ecosystems::{Ecosystem, EcosystemError, is_manifest, within};

// --- [VALUES] --------------------------------------------------------------------------

const REFUSALS: &str = "source-refusals.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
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
    #[error("could not be read from the checkout")]
    Unreadable,
    #[error("is not a regular file")]
    NotFile,
    #[error("is not a directory")]
    NotDirectory,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SourceError {
    #[error("{}", paths.iter().format_with("; ", |(path, reason), write| write(&format_args!("`{path}` {reason}"))))]
    Refused { paths: NEVec<(BString, Refusal)> },
    #[error("`{}` is no UTF-8 path, which BuildKit requires", path.display())]
    NonUtf8 { path: PathBuf },
    #[error("`{}` is not UTF-8 text", path.display())]
    Text { path: PathBuf, source: core::str::Utf8Error },
    #[error("could not read the pattern `{pattern}` in `{}`", path.display())]
    Ignore { path: PathBuf, pattern: String, source: io::Error },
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
        blocking(move || {
            let _storage = snapshot.storage;
            work(snapshot.git.to_thread_local(), snapshot.tree)
        })
        .await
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

    pub(crate) fn pack(&self, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> { pack_tree(&self.git.to_thread_local(), self.tree, layer) }

    pub(crate) fn unpack(files: &mut Archive<impl Read>, expected: ObjectId) -> Result<Self, SourceError> {
        let (storage, git) = bare(expected.kind())?;
        let tree = restore_tree(&git.to_thread_local(), files, expected)?;
        Ok(Self { tree, git, storage: Arc::new(storage) })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedTree {
    tree: String,
    refused: Vec<(Vec<u8>, Refusal)>,
}

impl ArchivedTree {
    #[must_use]
    pub fn tree(&self) -> &str { &self.tree }

    pub async fn materialize(&self, bytes: Vec<u8>) -> Result<TempDir, SourceError> {
        let expected = ObjectId::from_hex(self.tree.as_bytes()).map_err(io::Error::other)?;
        let mut refused = self.refused.clone();
        blocking(move || {
            let view = tempfile::tempdir()?;
            let creation = gix::create::Options { object_hash: Some(expected.kind()), ..gix::create::Options::default() };
            let git = ThreadSafeRepository::init_opts(view.path(), gix::create::Kind::WithWorktree, creation, options())?;
            let repository = git.to_thread_local();
            let found = restore_tree(&repository, &mut Archive::new(bytes.as_slice()), expected)?;
            let mut index = repository.index_from_tree(&found)?;
            let permissions = repository.objects.shared_repository_permissions;
            refused.extend(populate(repository, &mut index, view.path())?.map(|(path, reason)| (path.to_vec(), reason)));
            index.write(gix::index::write::Options::default(), permissions)?;
            fs_err::write(view.path().join(".git").join(REFUSALS), serde_json::to_vec(&refused).map_err(io::Error::other)?)?;
            Ok(view)
        })
        .await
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
        blocking(move || {
            let checkout = checkout.map_or_else(|| git::checkout(&folder), Ok)?;
            let refusals = checkout.repository.git_dir().join(REFUSALS);
            let mut captured = checkout.capture(&folder)?;
            let refused = zirbana_filesystem::existing(fs_err::read(refusals))?;
            let refused = refused.as_deref().map(zirbana_registry::decode::<Vec<(Vec<u8>, Refusal)>>).transpose().map_err(io::Error::other)?.unwrap_or_default();
            captured.refusals.extend(refused.into_iter().map(|(path, reason)| (BString::from(path), reason)));
            Ok(captured)
        })
        .await
    }

    pub async fn archive(&self) -> Result<(ArchivedTree, Vec<u8>), SourceError> {
        let refused = self.refusals.clone();
        self.source
            .open(move |repository, tree| {
                let mut editor = repository.edit_tree(tree)?;
                refused.iter().map(|(path, _)| path).unique().try_for_each(|path| editor.remove(path.as_bstr()).map(drop))?;
                let archived = editor.write()?.detach();
                let refused = refused.into_iter().unique().map(|(path, reason)| (path.to_vec(), reason)).collect();
                let mut archive = Builder::new(Vec::new());
                pack_tree(&repository, archived, &mut archive)?;
                Ok((ArchivedTree { tree: archived.to_string(), refused }, archive.into_inner()?))
            })
            .await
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
                        (true, _) => repository.try_find_object(entry.id).ok().flatten().map_or_default(|blob| blob.detach().data),
                        (false, _) => Vec::new(),
                    };
                    Some((path.to_owned(), bytes))
                });
                Ok(held.collect())
            })
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn discover(self, selected: Option<&Path>) -> Result<Vec<(PathBuf, Result<Candidate, EcosystemError>)>, SourceError> {
        self.manifests().await?;
        let held = self.manifests.into_inner().unwrap_or_default();
        let selected = selected.map(Path::to_owned);
        blocking(move || Ok(discovery::discover(&held, selected.as_deref()).collect())).await
    }

    pub async fn checkout(&mut self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        if projects.is_empty() {
            return Ok(tempfile::tempdir()?);
        }
        let folders = projects.iter().filter_map(|project| within(project.folder())).collect::<BTreeSet<_>>();
        let files = Arc::clone(&self.files);
        let refused = self.refusals.iter().map(|(path, _)| path_from_bytes(path).to_owned()).collect::<BTreeSet<_>>();
        let (view, failures) = self
            .source
            .open(move |repository, _| {
                let (view, mut index) = (tempfile::tempdir()?, State::clone(&files));
                let is_wanted = |path: &Path, mode: Mode| {
                    !path.ancestors().any(|ancestor| refused.contains(ancestor))
                        && (mode == Mode::SYMLINK || folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.is_compiler_input(path)))
                };
                for (entry, _) in index.entries_mut_with_paths().filter(|(entry, path)| !is_wanted(path_from_bytes(path), entry.mode)) {
                    entry.flags.insert(Flags::SKIP_WORKTREE);
                }
                let failures = populate(repository, &mut index, view.path())?;
                Ok((view, failures))
            })
            .await?;
        self.refusals.extend(failures);
        Ok(view)
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let (inputs, outside): (BTreeSet<_>, Vec<_>) = inputs.into_iter().map(|path| within(&path).ok_or_else(|| (path_bytes(&path), Refusal::Absent))).partition_result();
        let is_read = |path: &Path| inputs.iter().any(|input| path.starts_with(input) || input.starts_with(path));
        refuse(outside.into_iter().chain(self.refusals.iter().filter(|(path, _)| is_read(path_from_bytes(path))).cloned()).collect())?;
        if inputs.contains(Path::new("")) {
            return Ok(self.source.clone());
        }
        let selecting = self.source.open(move |repository, tree| {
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn bare(hash: Kind) -> Result<(TempDir, ThreadSafeRepository), SourceError> {
    let storage = tempfile::tempdir()?;
    let creation = gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() };
    let repository = ThreadSafeRepository::init_opts(storage.path(), gix::create::Kind::Bare, creation, options())?;
    Ok((storage, repository))
}

fn populate(repository: Repository, index: &mut State, path: &Path) -> Result<impl Iterator<Item = (BString, Refusal)> + use<>, SourceError> {
    let options = checkout::Options {
        validate: component::Options { protect_windows: false, ..component::Options::default() },
        destination_is_initially_empty: true,
        keep_going: true,
        ..checkout::Options::new(Pipeline::new(gix::command::Context::default(), repository.object_hash(), pipeline::Options::default()))
    };
    let result = checkout(index, path, repository.objects.into_arc()?, &Discard, &Discard, &AtomicBool::new(false), options)?;
    let unread = result.errors.into_iter().map(|error| error.path).chain(result.collisions.into_iter().map(|collision| collision.path));
    Ok(unread.chain(result.delayed_paths_unprocessed).map(|name| (name, Refusal::Unreadable)))
}

fn restore_tree(repository: &Repository, files: &mut Archive<impl Read>, expected: ObjectId) -> Result<ObjectId, SourceError> {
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
    (found == expected).then_some(found).ok_or(SourceError::Changed { expected, found })
}

fn pack_tree(repository: &Repository, tree: ObjectId, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> {
    for Entry { mode, filepath, oid } in entries(repository, tree)?.into_iter().filter(|entry| !entry.mode.is_tree()) {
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
