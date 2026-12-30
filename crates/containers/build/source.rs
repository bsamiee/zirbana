// --- [MODULES] -------------------------------------------------------------------------

mod archive;
mod baseline;
mod ignore;
mod reader;
mod refusals;
mod snapshot;
mod status;
mod worktree;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::object::tree::EntryKind;
use gix::{ObjectId, Repository};
use itertools::{EitherOrBoth, Itertools};
use rpds::RedBlackTreeMapSync;
use tempfile::TempDir;
use tokio::sync::OnceCell;

use crate::ecosystems::{Ecosystem, Role, within};
use crate::source::baseline::Captured;
use crate::source::ignore::Rules;
use crate::source::refusals::refuse;
use crate::source::snapshot::{Store, blocking, difference, populate};
use crate::source::status::Status;
use crate::source::worktree::Worktree;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Created,
    Modified,
    Removed,
}

#[derive(Clone, derive_more::Debug)]
pub struct WorkingTree {
    source: Snapshot,
    #[debug(skip)]
    files: RedBlackTreeMapSync<PathBuf, File>,
    refusals: Arc<BTreeMap<PathBuf, Refusal>>,
    #[debug(skip)]
    baseline: Arc<Baseline>,
    manifests: OnceCell<Arc<BTreeMap<String, Vec<u8>>>>,
}

impl WorkingTree {
    pub async fn read(folder: &Path, earlier: Option<&Self>) -> Result<Self, SourceError> {
        let (folder, earlier) = (fs_err::tokio::canonicalize(folder).await?, earlier.cloned());
        let worktree = Worktree::discover(folder.clone()).await?;
        let reading = blocking(move || {
            let hash = worktree.as_ref().map_or_default(|worktree| worktree.index.object_hash());
            let earlier = earlier.as_ref().filter(|earlier| earlier.tree().kind() == hash);
            let store = earlier.map_or_else(|| Store::create(hash), |earlier| Ok(earlier.source.store.clone()))?;
            let status = Status::read(worktree.map_or_else(|| Worktree::plain(&store, folder), Ok)?)?;
            let store = store.link(status.databases())?;
            let Captured { tree, refusals, baseline } = status.capture(&store, earlier.map(|earlier| &*earlier.baseline))?;
            let source = Snapshot { tree, store };
            let files = source.files(earlier)?;
            Ok(Self { source, files, refusals: Arc::new(refusals), baseline: Arc::new(baseline), manifests: OnceCell::new() })
        });
        reading.await
    }

    #[must_use]
    pub fn changes(&self, earlier: &Self) -> BTreeMap<PathBuf, Edit> {
        let pairs = self.files.iter().merge_join_by(&earlier.files, |(path, _), (other, _)| path.cmp(other));
        let edits = pairs.filter_map(|pair| match pair {
            EitherOrBoth::Left((path, _)) => Some((path.clone(), Edit::Created)),
            EitherOrBoth::Both((path, file), (_, former)) => (file != former).then(|| (path.clone(), Edit::Modified)),
            EitherOrBoth::Right((path, _)) => Some((path.clone(), Edit::Removed)),
        });
        edits.collect()
    }

    // --- [CONTENT]

    #[must_use]
    pub const fn tree(&self) -> ObjectId { self.source.tree }

    pub fn paths(&self) -> impl Iterator<Item = &Path> { self.files.keys().chain(self.refusals.keys()).map(PathBuf::as_path) }

    pub(crate) const fn baseline(&self) -> &Arc<Baseline> { &self.baseline }

    pub(crate) fn refusal(&self, path: &Path) -> Option<Refusal> { self.refusals.get(path).copied() }

    pub async fn manifests(&self) -> Result<&Arc<BTreeMap<String, Vec<u8>>>, SourceError> {
        let reading = || {
            let (files, refusals) = (self.files.clone(), Arc::clone(&self.refusals));
            self.source.open(move |repository, _| {
                let captured = files.iter().filter_map(|(path, file)| {
                    let bytes = match (Role::of(path).is_some_and(Role::is_manifest), file.kind) {
                        (true, EntryKind::Link) => return None,
                        (true, _) => repository.try_find_object(file.id).ok().flatten().map_or_default(|blob| blob.detach().data),
                        (false, _) => Vec::new(),
                    };
                    Some((path.to_str()?.to_owned(), bytes))
                });
                let refused = refusals.keys().filter_map(|path| Some((path.to_str()?.to_owned(), Vec::new())));
                Ok(Arc::new(captured.chain(refused).collect()))
            })
        };
        self.manifests.get_or_try_init(reading).await
    }

    pub async fn archive(&self) -> Result<ArchivedTree, SourceError> { ArchivedTree::new(&self.source, BTreeMap::clone(&self.refusals)).await }

    // --- [VIEWS]

    pub async fn checkout(self, projects: Vec<Ecosystem>) -> Result<(Self, TempDir), SourceError> {
        if projects.is_empty() {
            return Ok((self, tempfile::tempdir()?));
        }
        let folders = projects.iter().filter_map(|project| within(project.folder())).collect::<BTreeSet<_>>();
        let is_input = move |path: &Path| folders.iter().any(|folder| path.starts_with(folder)) || projects.iter().any(|project| project.is_compiler_input(path));
        let writing = blocking(move || {
            let (view, repository) = (tempfile::tempdir()?, self.source.store.repository());
            let (_, unwritten) = populate(&repository, self.files.iter().filter(|(path, file)| file.kind == EntryKind::Link || is_input(path)), view.path())?;
            let tree = edit_tree(&repository, self.source.tree, unwritten.keys().map(|path| (path, None)))?;
            let refusals = Arc::new(BTreeMap::clone(&self.refusals).into_iter().chain(unwritten).collect());
            Ok((Self { refusals, ..self.at(tree)? }, view))
        });
        writing.await
    }

    pub(crate) async fn with_files(&self, files: BTreeMap<String, Vec<u8>>) -> Result<Self, SourceError> {
        let (working, tree) = (self.clone(), self.source.with_files(files).await?.tree);
        blocking(move || working.at(tree)).await
    }

    fn at(&self, tree: ObjectId) -> Result<Self, SourceError> {
        let source = Snapshot { tree, store: self.source.store.clone() };
        let files = source.files(Some(self))?;
        Ok(Self { source, files, refusals: Arc::clone(&self.refusals), baseline: Arc::clone(&self.baseline), manifests: OnceCell::new() })
    }

    // --- [SELECTIONS]

    pub async fn scope(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, SourceError> {
        let (inputs, outside): (BTreeSet<_>, Vec<_>) = inputs.into_iter().map(|path| within(&path).ok_or((path, Refusal::Absent))).partition_result();
        let is_read = |path: &Path| inputs.iter().any(|input| path.starts_with(input) || input.starts_with(path));
        refuse(outside.iter().map(|(path, reason)| (path, reason)).chain(self.refusals.iter().filter(|(path, _)| is_read(path))))?;
        let selecting = self.source.derive(move |repository, tree| {
            let files = inputs.into_iter().map(|path| find(repository, tree, &path).map(|file| (path, file))).collect::<Result<Vec<_>, _>>()?;
            refuse(files.iter().filter(|(_, file)| file.is_none()).map(|(path, _)| (path, &Refusal::Absent)))?;
            edit_tree(repository, ObjectId::empty_tree(repository.object_hash()), files)
        });
        selecting.await
    }

    pub(crate) async fn text(&self, path: PathBuf) -> Result<String, SourceError> {
        let refusals = Arc::clone(&self.refusals);
        self.source.open(move |repository, tree| text(&repository, tree, &refusals, &path)?.ok_or_else(|| SourceError::refused(path, Refusal::Absent))).await
    }

    pub(crate) async fn context(&self, folder: PathBuf, ignore_files: Vec<PathBuf>) -> Result<Snapshot, SourceError> {
        let refusals = Arc::clone(&self.refusals);
        let selecting = self.source.derive(move |repository, tree| {
            let patterns = ignore_files.iter().find_map(|file| text(repository, tree, &refusals, file).map(|text| Some((file, text?))).transpose()).transpose()?;
            let rules = patterns.map_or_else(|| Ok(Rules::default()), |(file, text)| Rules::parse(file, &text))?;
            let is_kept = |path: &Path, refusal: Refusal| if refusal.is_folder() { rules.keeps_below(path) } else { rules.keeps(path) };
            let is_read = |path: &Path, refusal: Refusal| folder.starts_with(path) || path.strip_prefix(&folder).is_ok_and(|path| is_kept(path, refusal));
            refuse(refusals.iter().filter(|(path, refusal)| is_read(path, **refusal)))?;
            match find(repository, tree, &folder)? {
                Some(File { kind: EntryKind::Tree, id }) if rules.is_empty() => Ok(id),
                Some(File { kind: EntryKind::Tree, id }) => select(repository, id, |path| rules.keeps(path)),
                Some(_) => Err(SourceError::refused(folder, Refusal::NotDirectory)),
                None if refusals.keys().any(|path| path.starts_with(&folder)) => Ok(ObjectId::empty_tree(repository.object_hash())),
                None => Err(SourceError::refused(folder, Refusal::Absent)),
            }
        });
        selecting.await
    }

    pub(crate) async fn compose(&self, folders: Vec<(&'static str, Snapshot)>) -> Result<Snapshot, SourceError> {
        let composing = self.source.derive(move |repository, _| {
            let empty = ObjectId::empty_tree(repository.object_hash());
            let parts = folders.iter().filter(|(_, part)| part.tree != empty).map(|(folder, part)| (folder, Some(File { kind: EntryKind::Tree, id: part.tree })));
            edit_tree(repository, empty, parts)
        });
        composing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    fn files(&self, earlier: Option<&WorkingTree>) -> Result<RedBlackTreeMapSync<PathBuf, File>, SourceError> {
        let from = earlier.map_or_else(|| ObjectId::empty_tree(self.tree.kind()), WorkingTree::tree);
        let mut files = earlier.map_or_else(RedBlackTreeMapSync::new_sync, |earlier| earlier.files.clone());
        difference(&self.store.repository(), from, self.tree)?.into_iter().for_each(|(path, file)| match file {
            Some(file) => files.insert_mut(path, file),
            None => drop(files.remove_mut(&path)),
        });
        Ok(files)
    }
}

fn text(repository: &Repository, tree: ObjectId, refusals: &BTreeMap<PathBuf, Refusal>, path: &Path) -> Result<Option<String>, SourceError> {
    refuse(refusals.iter().filter(|(refused, _)| path.starts_with(refused)))?;
    let read = |File { kind, id }| {
        matches!(kind, EntryKind::Blob | EntryKind::BlobExecutable).ok_or_else(|| SourceError::refused(path, Refusal::NotFile))?;
        let bytes = repository.try_find_object(id)?.map(|object| object.detach().data).ok_or_else(|| SourceError::refused(path, Refusal::Unfetched))?;
        String::from_utf8(bytes).map_err(|error| SourceError::Text { path: path.to_owned(), source: error.utf8_error() })
    };
    find(repository, tree, path)?.map(read).transpose()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use archive::ArchivedTree;
pub(crate) use archive::append;
pub(crate) use baseline::Baseline;
pub use refusals::{Refusal, SourceError};
pub use snapshot::Snapshot;
pub(crate) use snapshot::{File, edit_tree, entries, find, path_from_bytes, permissions, select};
