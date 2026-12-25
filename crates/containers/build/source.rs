mod git;
mod jujutsu;
mod submodules;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

use fs_err::os::unix::fs::OpenOptionsExt;
use gix::bstr::{BString, ByteSlice};
use gix::config::tree::Core;
use gix::hash::Kind;
use gix::object::tree::EntryKind;
use gix::traverse::tree::Recorder;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tar::{EntryType, Header};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_filesystem::{cache, existing};
use zirbana_registry::layout::{Files, Layer};

use crate::ecosystems::{Ecosystem, is_manifest, normalize, rust};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("holds a Git LFS pointer in place of the file")]
    LfsPointer,
    #[error("is a submodule with uncommitted work, which its commit leaves out")]
    DirtySubmodule,
    #[error("is a submodule with no checkout to read")]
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
    #[error("`{}` is outside the source tree", path.display())]
    Outside { path: PathBuf },
    #[error("`{}` is absent from the captured source", path.display())]
    Missing { path: PathBuf },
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
    storage: Arc<TempDir>,
}

impl Snapshot {
    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.tree }

    #[must_use]
    pub fn repository(&self) -> &Path { self.storage.path() }

    pub(crate) async fn open<T: Send + 'static>(&self, work: impl FnOnce(Repository, ObjectId) -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> {
        let snapshot = self.clone();
        blocking(move || work(gix::open(snapshot.repository())?, snapshot.tree)).await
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
        visit(
            &gix::open(self.repository())?,
            self.tree,
            |_, _| true,
            |path, kind, blob| {
                let mut header = Header::new_gnu();
                header.set_mode(permissions(kind));
                header.set_size(u64::try_from(blob.len()).map_err(io::Error::other)?);
                if kind == EntryKind::Link {
                    header.set_entry_type(EntryType::Symlink);
                    header.set_size(0);
                    layer.append_link(&mut header, path, OsStr::from_bytes(blob))
                } else {
                    layer.append_data(&mut header, path, blob)
                }
            },
        )
    }

    pub(crate) fn unpack(files: &mut Files, hash: Kind) -> Result<Self, SourceError> {
        let (storage, repository) = bare(hash)?;
        let repository = repository.to_thread_local();
        let mut editor = repository.edit_tree(ObjectId::empty_tree(hash))?;
        for entry in files.entries()? {
            let mut entry = entry?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            let (kind, bytes) = match entry.link_name_bytes() {
                Some(target) => (EntryKind::Link, target.into_owned()),
                None if entry.header().mode()? & 0o100 == 0 => (EntryKind::Blob, bytes),
                None => (EntryKind::BlobExecutable, bytes),
            };
            editor.upsert(entry.path_bytes().as_bstr(), kind, repository.write_blob(bytes)?)?;
        }
        Ok(Self { tree: editor.write()?.detach(), storage: Arc::new(storage) })
    }
}

#[derive(Debug)]
pub struct WorkingTree {
    source: Snapshot,
    refused: Vec<(BString, Refusal)>,
    manifests: OnceCell<BTreeMap<String, Vec<u8>>>,
}

struct Captured {
    tree: ObjectId,
    prefix: PathBuf,
    refused: Vec<(BString, Refusal)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl WorkingTree {
    pub async fn read(cache: &Path, folder: &Path) -> Result<Self, SourceError> {
        let folder = fs_err::tokio::canonicalize(folder).await?;
        let kept = cache.join(hex::encode(Hash::hash(folder.as_os_str().as_bytes())));
        let jujutsu = jujutsu::working_copy(&folder).await?;
        blocking(move || {
            let mut repository = match &jujutsu {
                Some(copy) => gix::open(&copy.store)?,
                None => git::discover(&folder, &kept)?,
            };
            let submodules = submodules::checkouts(&repository)?;
            let storage = git::overlay(&mut repository, submodules.values())?;
            let Captured { tree, prefix, refused } = match jujutsu {
                Some(copy) => copy.capture(&repository)?,
                None => git::capture(&repository, &folder)?,
            };
            let root = submodules.keys().try_fold(tree, |held, path| submodules::embed(&repository, held, path))?;
            let project = if prefix.as_os_str().is_empty() {
                root
            } else {
                let held = repository.find_tree(root)?.lookup_entry_by_path(&prefix)?.filter(|entry| entry.mode().is_tree());
                held.map_or_else(|| ObjectId::empty_tree(repository.object_hash()), |entry| entry.object_id())
            };
            let within = |path: BString| Path::new(OsStr::from_bytes(&path)).strip_prefix(&prefix).ok().map(|path| BString::from(path.as_os_str().as_bytes()));
            let refused = refused.into_iter().filter_map(|(path, reason)| Some((within(path)?, reason))).collect();
            Ok(Self { source: Snapshot { tree: project, storage: Arc::new(storage) }, refused, manifests: OnceCell::new() })
        })
        .await
    }

    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.source.tree }

    pub async fn manifests(&self) -> Result<&BTreeMap<String, Vec<u8>>, SourceError> {
        let reading = async || {
            let reading = self.source.open(|repository, tree| {
                let mut read = BTreeMap::new();
                visit(
                    &repository,
                    tree,
                    |path, kind| kind != EntryKind::Link && is_manifest(path),
                    |path, _, blob| {
                        read.extend(path.to_str().map(|named| (named.to_owned(), if rust::is_source(path) { Vec::new() } else { blob.to_vec() })));
                        Ok(())
                    },
                )?;
                Ok(read)
            });
            reading.await
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn checkout(&self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        let folders = projects.iter().map(|project| normalize(project.folder())).map(PathBuf::from).collect::<BTreeSet<_>>();
        self.admit(&folders)?;
        let writing = self.source.open(move |repository, tree| {
            let view = tempfile::tempdir()?;
            let wanted = |path: &Path, kind| {
                !projects.is_empty() && (kind == EntryKind::Link || folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.compiler_input(path)))
            };
            visit(&repository, tree, wanted, |path, kind, blob| {
                let file = view.path().join(path);
                file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
                if kind == EntryKind::Link {
                    fs_err::os::unix::fs::symlink(OsStr::from_bytes(blob), file)
                } else {
                    fs_err::OpenOptions::new().create_new(true).write(true).mode(permissions(kind)).open(file)?.write_all(blob)
                }
            })?;
            Ok(view)
        });
        writing.await
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let inputs = inputs
            .into_iter()
            .map(|path| match path.normalize_lexically() {
                Ok(normal) if normal.is_relative() => Ok(normal.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>()),
                Ok(_) | Err(_) => Err(SourceError::Outside { path }),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        self.admit(&inputs)?;
        let selecting = self.source.open(move |repository, tree| {
            let whole = inputs.contains(Path::new(""));
            let source = repository.find_tree(tree)?;
            let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
            for path in inputs.iter().filter(|input| !whole && !input.ancestors().skip(1).any(|above| inputs.contains(above))) {
                let entry = source.lookup_entry_by_path(path)?.ok_or_else(|| SourceError::Missing { path: path.clone() })?;
                selected.upsert(path.as_os_str().as_bytes().as_bstr(), entry.mode().kind(), entry.object_id())?;
            }
            let tree = if whole { tree } else { selected.write()?.detach() };
            refuse(entries(&repository, tree)?.into_iter().filter(|entry| entry.mode.is_commit()).map(|entry| (entry.filepath, Refusal::Uninitialized)).collect())?;
            Ok(tree)
        });
        Ok(Snapshot { tree: selecting.await?, storage: Arc::clone(&self.source.storage) })
    }

    fn admit(&self, inputs: &BTreeSet<PathBuf>) -> Result<(), SourceError> {
        let within = |path: &BString| inputs.iter().any(|input| Path::new(OsStr::from_bytes(path)).starts_with(input));
        refuse(self.refused.iter().filter(|(path, _)| within(path)).cloned().collect())
    }
}

fn refuse(paths: Vec<(BString, Refusal)>) -> Result<(), SourceError> { NEVec::try_from_vec(paths).map_or(Ok(()), |paths| Err(SourceError::Refused { paths })) }

pub(crate) fn entries(repository: &Repository, tree: ObjectId) -> Result<Vec<Entry>, SourceError> {
    let mut seen = Recorder::default();
    repository.find_tree(tree)?.traverse().depthfirst(&mut seen)?;
    Ok(seen.records)
}

fn visit(repository: &Repository, tree: ObjectId, wanted: impl Fn(&Path, EntryKind) -> bool, mut each: impl FnMut(&Path, EntryKind, &[u8]) -> io::Result<()>) -> Result<(), SourceError> {
    for Entry { mode, filepath, oid } in entries(repository, tree)? {
        let (path, kind) = (Path::new(OsStr::from_bytes(&filepath)), mode.kind());
        if !matches!(kind, EntryKind::Tree | EntryKind::Commit) && wanted(path, kind) {
            each(path, kind, &repository.find_blob(oid)?.data)?;
        }
    }
    Ok(())
}

pub(crate) fn permissions(kind: EntryKind) -> u32 { if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 } }

fn bare(hash: Kind) -> Result<(TempDir, ThreadSafeRepository), SourceError> {
    let storage = tempfile::tempdir()?;
    let options = gix::create::Options { object_hash: Some(hash), ..gix::create::Options::default() };
    let repository = ThreadSafeRepository::init(storage.path(), gix::create::Kind::Bare, options)?;
    Ok((storage, repository))
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> { task::spawn_blocking(work).await.map_err(io::Error::from)? }

// --- [CACHE]

impl WorkingTree {
    pub async fn prune(cache: PathBuf, oldest: Timestamp) -> io::Result<(usize, Vec<SourceError>)> {
        cache::prune(cache, move |repository, kind| {
            let is_abandoned = || match existing(fs_err::metadata(repository))? {
                Some(held) => Ok(Timestamp::try_from(held.modified()?).map_err(io::Error::other)? < oldest),
                None => Ok(false),
            };
            let Some(bytes) = kind.is_dir().then(|| existing(fs_err::read(repository.join("config")))).transpose()? else { return Ok(false) };
            let Some(bytes) = bytes else { return is_abandoned() };
            let config = gix::config::File::from_bytes_no_includes(&bytes, gix::config::file::Metadata::from(gix::config::Source::Local), gix::config::file::init::Options::default())?;
            let Some(worktree) = config.string(Core::WORKTREE) else { return is_abandoned() };
            Ok(existing(fs_err::metadata(gix::path::from_bstring(worktree)?))?.is_none())
        })
        .await
    }
}
