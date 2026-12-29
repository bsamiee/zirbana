// --- [MODULES] -------------------------------------------------------------------------

mod archive;
mod dockerfile;
mod git;
mod jujutsu;
mod snapshot;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::index::State;
use gix::index::entry::{Flags, Mode};
use gix::object::tree::EntryKind;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_terminal::process::CommandError;

use crate::ecosystems::discovery::{self, Candidate};
use crate::ecosystems::{Ecosystem, EcosystemError, is_manifest, within};
use crate::source::git::{Baseline, Checkout};
use crate::source::snapshot::{edit_tree, populate, reindex};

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Descendant {
    File(Vec<u8>),
    Unlisted(Vec<u8>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Unavailable {
    reason: Refusal,
    descendants: BTreeSet<Descendant>,
}

impl From<Refusal> for Unavailable {
    fn from(reason: Refusal) -> Self { Self { reason, descendants: BTreeSet::new() } }
}

#[derive(Clone, derive_more::Debug)]
pub struct WorkingTree {
    source: Snapshot,
    #[debug(skip)]
    files: Arc<State>,
    refusals: Arc<BTreeMap<BString, Unavailable>>,
    folders: Arc<BTreeSet<PathBuf>>,
    #[debug(skip)]
    baseline: Arc<Baseline>,
    manifests: OnceCell<Arc<BTreeMap<String, Vec<u8>>>>,
}

impl WorkingTree {
    pub async fn read(folder: &Path, earlier: Option<&Self>) -> Result<Self, SourceError> {
        let folder = fs_err::tokio::canonicalize(folder).await?;
        let checkout = jujutsu::checkout(&folder).await?;
        let earlier = earlier.cloned();
        blocking(move || checkout.map_or_else(|| Checkout::discover(&folder), Ok)?.capture(&folder, earlier.as_ref())).await
    }

    pub async fn changes(&self, earlier: &Self) -> Result<BTreeMap<PathBuf, Edit>, SourceError> {
        let changes = self.source.changes(&earlier.source).await?;
        Ok(changes.into_iter().map(|(path, (edit, _))| (path_from_bytes(&path).to_owned(), edit)).collect())
    }

    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.source.tree }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        let files = self.files.entries().iter().map(move |entry| path_from_bytes(entry.path(&self.files)));
        files.chain(self.refusals.keys().map(|path| path_from_bytes(path)))
    }

    pub(crate) fn folders(&self) -> &BTreeSet<PathBuf> { &self.folders }

    pub async fn manifests(&self) -> Result<&Arc<BTreeMap<String, Vec<u8>>>, SourceError> {
        let reading = || {
            let files = Arc::clone(&self.files);
            let refusals = Arc::clone(&self.refusals);
            self.source.open(move |repository, _| {
                let tracked = files.entries().iter().filter_map(|entry| {
                    let path = entry.path(&files).to_str().ok()?;
                    let bytes = match (is_manifest(Path::new(path)), entry.mode) {
                        (true, Mode::SYMLINK) => return None,
                        (true, _) => repository.try_find_object(entry.id).ok().flatten().map_or_default(|blob| blob.detach().data),
                        (false, _) => Vec::new(),
                    };
                    Some((path.to_owned(), bytes))
                });
                let unavailable = refusals.keys().filter_map(|path| Some((path.to_str().ok()?.to_owned(), Vec::new())));
                Ok(Arc::new(tracked.chain(unavailable).collect()))
            })
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn discover(self, selected: Option<&Path>) -> Result<Vec<(PathBuf, Result<Candidate, EcosystemError>)>, SourceError> {
        self.manifests().await?;
        let manifests = self.manifests.into_inner().unwrap_or_default();
        let selected = selected.map(Path::to_owned);
        blocking(move || Ok(discovery::discover(&manifests, selected.as_deref(), |path| self.refusals.get(path.as_bytes()).map(|failure| failure.reason)).collect())).await
    }

    pub async fn checkout(&mut self, projects: Vec<Ecosystem>) -> Result<TempDir, SourceError> {
        if projects.is_empty() {
            return Ok(tempfile::tempdir()?);
        }
        let folders = projects.iter().filter_map(|project| within(project.folder())).collect::<BTreeSet<_>>();
        let files = Arc::clone(&self.files);
        let (view, omitted) = self
            .source
            .open(move |repository, tree| {
                let (view, mut index) = (tempfile::tempdir()?, State::clone(&files));
                let is_input =
                    |path: &Path, mode: Mode| mode == Mode::SYMLINK || folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.is_compiler_input(path));
                let skipped = index.entries_mut_with_paths().filter(|(entry, path)| !is_input(path_from_bytes(path), entry.mode));
                skipped.for_each(|(entry, _)| entry.flags.insert(Flags::SKIP_WORKTREE));
                let failures = populate(&repository, &mut index, view.path())?.collect::<BTreeMap<_, _>>();
                let omitted = (!failures.is_empty()).then(|| {
                    let readable = edit_tree(&repository, tree, failures.keys().map(|path| (path.as_bstr(), None)))?;
                    let listing = reindex(&repository, &files, tree, readable)?;
                    Ok::<_, SourceError>((failures, readable, listing))
                });
                Ok((view, omitted.transpose()?))
            })
            .await?;
        if let Some((failures, readable, listing)) = omitted {
            Arc::make_mut(&mut self.refusals).extend(failures);
            self.source.tree = readable;
            self.files = Arc::new(listing);
            self.manifests = OnceCell::new();
        }
        Ok(view)
    }

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let (mut inputs, outside): (BTreeSet<_>, Vec<_>) = inputs.into_iter().map(|path| within(&path).ok_or_else(|| (path_bytes(&path), Refusal::Absent))).partition_result();
        let is_read = |path: &Path, _: &Unavailable| inputs.iter().any(|input| path.starts_with(input) || input.starts_with(path));
        refuse(outside.into_iter().chain(refusals_matching(&self.refusals, is_read)).collect())?;
        if inputs.remove(Path::new("")) {
            let absent = inputs.iter().map(|path| path.as_os_str().as_bytes().as_bstr()).filter(|path| self.files.entry_by_path(path).is_none() && !self.files.path_is_directory(path));
            refuse(absent.map(|path| (path.to_owned(), Refusal::Absent)).collect())?;
            return Ok(self.source.clone());
        }
        let selecting = self.source.open(move |repository, tree| {
            let source = repository.find_tree(tree)?;
            let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
            let absent = inputs.into_iter().map(|path| match source.lookup_entry_by_path(&path)? {
                Some(entry) => selected.upsert(path_bytes(&path), entry.mode().kind(), entry.object_id()).map(|_| None),
                None => Ok(Some((path_bytes(&path), Refusal::Absent))),
            });
            refuse(absent.flatten_ok().collect::<Result<_, _>>()?)?;
            Ok(selected.write()?.detach())
        });
        Ok(Snapshot { tree: selecting.await?, ..self.source.clone() })
    }

    pub(crate) async fn compose(&self, folders: Vec<(&'static str, Snapshot)>) -> Result<Snapshot, SourceError> {
        let composing = self.source.derive(move |repository, _| {
            let empty = ObjectId::empty_tree(repository.object_hash());
            let mut composed = repository.edit_tree(empty)?;
            folders.iter().filter(|(_, part)| part.tree != empty).try_for_each(|(folder, part)| composed.upsert(*folder, EntryKind::Tree, part.tree).map(drop))?;
            Ok(composed.write()?.detach())
        });
        composing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REFUSALS]

fn refusals_matching(refusals: &BTreeMap<BString, Unavailable>, selected: impl Fn(&Path, &Unavailable) -> bool) -> impl Iterator<Item = (BString, Refusal)> {
    refusals.iter().filter(move |(path, failure)| selected(path_from_bytes(path), failure)).map(|(path, failure)| (path.clone(), failure.reason))
}

fn refuse(paths: Vec<(BString, Refusal)>) -> Result<(), SourceError> { NEVec::try_from_vec(paths).map_or(Ok(()), |paths| Err(SourceError::Refused { paths })) }

// --- [PATHS]

fn path_from_bytes(path: &[u8]) -> &Path { Path::new(OsStr::from_bytes(path)) }

fn path_bytes(path: &Path) -> BString { BString::from(path.as_os_str().as_bytes()) }

fn child_path(folder: &BStr, name: &BStr) -> BString { path_bytes(&path_from_bytes(folder).join(path_from_bytes(name))) }

fn relative_path(folder: &BStr, path: &BStr) -> Option<BString> { path_from_bytes(path).strip_prefix(path_from_bytes(folder)).ok().map(path_bytes) }

// --- [THREADS]

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, SourceError> + Send + 'static) -> Result<T, SourceError> { task::spawn_blocking(work).await.map_err(io::Error::from)? }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archive::ArchivedTree;
pub use snapshot::{Edit, Snapshot};
pub(crate) use snapshot::{entries, permissions};
