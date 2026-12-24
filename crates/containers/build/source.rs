mod git;
mod jujutsu;
mod submodules;

use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::config::tree::Core;
use gix::objs::tree::EntryRef;
use gix::traverse::tree::{Recorder, Visit};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_filesystem::cache::{self, Entry};

use crate::ecosystems::{Ecosystem, is_manifest};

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
    prefix: PathBuf,
    submodules: Arc<BTreeMap<BString, PathBuf>>,
    storage: Arc<TempDir>,
}

impl Snapshot {
    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.tree }

    #[must_use]
    pub fn prefix(&self) -> &Path { &self.prefix }

    #[must_use]
    pub fn repository(&self) -> &Path { self.storage.path() }

    pub(crate) fn submodule(&self, path: &BString) -> Option<&Path> {
        let absolute = self.prefix.join(OsStr::from_bytes(path));
        self.submodules.get(absolute.as_os_str().as_bytes()).map(PathBuf::as_path)
    }
}

#[derive(Debug)]
pub struct WorkingTree {
    tree: ObjectId,
    project: ObjectId,
    prefix: PathBuf,
    refused: Vec<(BString, Refusal)>,
    submodules: Arc<BTreeMap<BString, PathBuf>>,
    storage: Arc<TempDir>,
    manifests: OnceCell<BTreeMap<String, Vec<u8>>>,
}

struct Captured {
    tree: ObjectId,
    prefix: PathBuf,
    refused: Vec<(BString, Refusal)>,
    submodules: BTreeMap<BString, PathBuf>,
}

pub(crate) struct TreeWalk<F> {
    paths: Recorder,
    observe: F,
}

impl<F> TreeWalk<F> {
    pub(crate) fn new(observe: F) -> Self { Self { paths: Recorder::default(), observe } }
}

impl<F> Visit for TreeWalk<F>
where F: FnMut(&BStr, &EntryRef<'_>) -> ControlFlow<(), bool>
{
    fn pop_back_tracked_path_and_set_current(&mut self) { self.paths.pop_back_tracked_path_and_set_current(); }

    fn pop_front_tracked_path_and_set_current(&mut self) { self.paths.pop_front_tracked_path_and_set_current(); }

    fn push_back_tracked_path_component(&mut self, component: &BStr) { self.paths.push_back_tracked_path_component(component); }

    fn push_path_component(&mut self, component: &BStr) { self.paths.push_path_component(component); }

    fn pop_path_component(&mut self) { self.paths.pop_path_component(); }

    fn visit_tree(&mut self, entry: &EntryRef<'_>) -> ControlFlow<(), bool> { (self.observe)(self.paths.path(), entry) }

    fn visit_nontree(&mut self, entry: &EntryRef<'_>) -> ControlFlow<(), bool> { (self.observe)(self.paths.path(), entry) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl WorkingTree {
    pub async fn capture(cache: &Path, folder: &Path) -> Result<Self, SourceError> {
        let folder = fs_err::tokio::canonicalize(folder).await?;
        let kept = cache.join(hex::encode(Hash::hash(folder.as_os_str().as_bytes())));
        let jujutsu = jujutsu::working_copy(&folder).await?;
        let capturing = task::spawn_blocking(move || {
            let mut repository = match &jujutsu {
                Some(copy) => gix::open(&copy.store)?,
                None => git::discover(&folder, &kept)?,
            };
            let storage = git::overlay(&mut repository)?;
            let Captured { tree, prefix, refused, submodules } = match jujutsu {
                Some(copy) => copy.capture(&repository)?,
                None => git::capture(&repository, &folder)?,
            };
            let project = if prefix.as_os_str().is_empty() {
                tree
            } else {
                let held = repository.find_tree(tree)?.lookup_entry_by_path(&prefix)?.filter(|entry| entry.mode().is_tree());
                held.map_or_else(|| ObjectId::empty_tree(repository.object_hash()), |entry| entry.object_id())
            };
            Ok(Self { tree, project, prefix, refused, submodules: Arc::new(submodules), storage: Arc::new(storage), manifests: OnceCell::new() })
        });
        capturing.await.map_err(io::Error::from)?
    }

    #[must_use]
    pub fn identity(&self) -> (ObjectId, &Path) { (self.project, &self.prefix) }

    pub async fn manifests(&self) -> Result<&BTreeMap<String, Vec<u8>>, SourceError> {
        self.manifests
            .get_or_try_init(async || {
                let (storage, project) = (Arc::clone(&self.storage), self.project);
                task::spawn_blocking(move || read_manifests(storage.path(), project)).await.map_err(io::Error::from)?
            })
            .await
    }

    pub async fn checkout(&self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        let view = tempfile::tempdir()?;
        if projects.is_empty() {
            return Ok(view);
        }
        let folders = projects.iter().map(|project| project.folder().to_owned()).collect();
        let snapshot = self.select(folders, projects).await?;
        snapshot.checkout(view).await
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> { self.select(inputs, Vec::new()).await }

    async fn select(&self, inputs: BTreeSet<PathBuf>, projects: Vec<Ecosystem>) -> Result<Snapshot, SourceError> {
        let inputs = inputs
            .into_iter()
            .map(|path| match path.normalize_lexically() {
                Ok(normal) if normal.is_relative() => Ok(normal.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>()),
                Ok(_) | Err(_) => Err(SourceError::Outside { path }),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let paths = inputs
            .iter()
            .filter(|input| !input.ancestors().skip(1).any(|above| inputs.contains(above)))
            .map(|input| self.prefix.components().chain(input.components()).collect::<PathBuf>())
            .collect::<Vec<_>>();
        let within = |path: &BString| paths.iter().any(|input| Path::new(OsStr::from_bytes(path)).starts_with(input));
        let refused = self.refused.iter().filter(|(path, _)| within(path)).cloned().collect();
        NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(SourceError::Refused { paths: refused }))?;
        let whole = matches!(paths.as_slice(), [path] if path.as_os_str().is_empty());
        let (storage, submodules, prefix, tree) = (Arc::clone(&self.storage), Arc::clone(&self.submodules), self.prefix.clone(), self.tree);
        let selecting = task::spawn_blocking(move || {
            let repository = gix::open(storage.path())?;
            let selected = if whole {
                tree
            } else {
                let source = repository.find_tree(tree)?;
                let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
                for path in &paths {
                    match source.lookup_entry_by_path(path)? {
                        Some(entry) => selected.upsert(path.as_os_str().as_bytes().as_bstr(), entry.mode().kind(), entry.object_id())?,
                        None if !projects.is_empty() => continue,
                        None => return Err(SourceError::Missing { path: path.clone() }),
                    };
                }
                if !projects.is_empty() {
                    let mut error = None;
                    let include = |path: &BStr, entry: &EntryRef<'_>| {
                        let relative = Path::new(OsStr::from_bytes(path));
                        if !relative.starts_with(&prefix) {
                            return ControlFlow::Continue(prefix.starts_with(relative));
                        }
                        if paths.iter().any(|project| relative.starts_with(project)) {
                            return ControlFlow::Continue(false);
                        }
                        if entry.mode.is_tree() {
                            return ControlFlow::Continue(true);
                        }
                        let adjacent = relative.parent().is_some_and(|parent| paths.iter().any(|project| project.starts_with(parent)));
                        let compiler = projects.iter().any(|project| project.compiler_input(relative));
                        if (adjacent || compiler || is_manifest(relative, false) || entry.mode.is_link())
                            && !entry.mode.is_commit()
                            && let Err(cause) = selected.upsert(path, entry.mode.kind(), entry.oid.to_owned())
                        {
                            error = Some(cause);
                            return ControlFlow::Break(());
                        }
                        ControlFlow::Continue(false)
                    };
                    let walked = source.traverse().depthfirst(&mut TreeWalk::new(include));
                    error.map_or(walked.map_err(SourceError::from), |cause| Err(cause.into()))?;
                }
                selected.write()?.detach()
            };
            Ok(Snapshot { tree: selected, prefix, submodules, storage })
        });
        selecting.await.map_err(io::Error::from)?
    }
}

fn read_manifests(repository: &Path, project: ObjectId) -> Result<BTreeMap<String, Vec<u8>>, SourceError> {
    let repository = gix::open(repository)?;
    let (mut manifests, mut failed) = (BTreeMap::new(), None);
    let observe = |path: &BStr, entry: &EntryRef<'_>| {
        let folder = entry.mode.is_tree();
        let Some(text) = path.to_str().ok().filter(|text| (folder || entry.mode.is_blob()) && is_manifest(Path::new(text), folder)) else { return ControlFlow::Continue(true) };
        match (!folder).then(|| repository.find_blob(entry.oid.to_owned()).map(|mut contents| contents.take_data())).transpose() {
            Ok(bytes) => {
                manifests.insert(text.to_owned(), bytes.unwrap_or_default());
                ControlFlow::Continue(true)
            }
            Err(error) => {
                failed = Some(error.into());
                ControlFlow::Break(())
            }
        }
    };
    let walked = repository.find_tree(project)?.traverse().depthfirst(&mut TreeWalk::new(observe)).map_err(SourceError::from);
    failed.map_or(walked, Err)?;
    Ok(manifests)
}

// --- [CACHE]

impl WorkingTree {
    pub async fn prune(cache: PathBuf, oldest: Timestamp) -> io::Result<(usize, Vec<SourceError>)> {
        cache::prune(cache, oldest, |repository, kind| {
            if !kind.is_dir() {
                return Ok(None);
            }
            let bytes = match fs_err::read(repository.join("config")) {
                Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(Some(Entry::Aging)),
                read => read?,
            };
            let config = gix::config::File::from_bytes_no_includes(&bytes, gix::config::file::Metadata::from(gix::config::Source::Local), gix::config::file::init::Options::default())?;
            let Some(worktree) = config.string(Core::WORKTREE) else { return Ok(Some(Entry::Aging)) };
            Ok((!fs_err::exists(gix::path::from_bstring(worktree)?)?).then_some(Entry::Orphaned))
        })
        .await
    }
}
