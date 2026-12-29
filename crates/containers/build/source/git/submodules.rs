use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::object::tree::EntryKind;
use gix::status::index_worktree::BuiltinSubmoduleStatus;
use gix::status::plumbing::index_as_worktree::traits::FastEq;
use gix::submodule::config::Ignore;
use gix::worktree::IndexPersistedOrInMemory;
use gix::{ObjectId, Repository};

use crate::source::git::reader::Reader;
use crate::source::git::worktree::{Readings, Status, Worktree};
use crate::source::git::{index_tree, without_lfs};
use crate::source::snapshot::File;
use crate::source::{Descendant, Refusal, SourceError, Unavailable, child_path, path_from_bytes, relative_path};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Submodule {
    path: BString,
    pub(super) tree: Result<(ObjectId, PathBuf), Refusal>,
    indexes: Vec<IndexPersistedOrInMemory>,
    untracked: Vec<BString>,
    pub(super) folders: BTreeSet<PathBuf>,
}

impl Submodule {
    pub(super) fn read_all(repository: &Repository, root: &Path, repositories: BTreeMap<BString, Option<ObjectId>>) -> Result<Vec<Self>, SourceError> {
        let modules = repository.submodules()?.into_iter().flatten().filter(|module| matches!(module.ignore(), Ok(Some(Ignore::All))));
        let pinned = modules.filter_map(|module| module.path().ok()).collect::<BTreeSet<_>>();
        let submodules = repositories.into_iter().flat_map(|(path, commit)| {
            let commit = commit.filter(|_| pinned.contains(&path));
            Self::read(root, &path, commit)
        });
        Ok(submodules.collect())
    }

    fn read(root: &Path, path: &BString, pinned: Option<ObjectId>) -> Vec<Self> {
        let folder = root.join(path_from_bytes(path));
        let unread = |reason| (Self { path: path.clone(), tree: Err(reason), indexes: Vec::new(), untracked: Vec::new(), folders: BTreeSet::from([folder.clone()]) }, BTreeSet::new());
        let (own, below) = match Self::open(&folder, path.as_bstr(), pinned) {
            Ok(opened) => opened.unwrap_or_else(|| unread(Refusal::Uninitialized)),
            Err(error) => {
                tracing::warn!(%path, %error, "could not read submodule");
                unread(Refusal::Unreadable)
            }
        };
        let below = below.into_iter().flat_map(|name| Self::read(root, &child_path(path.as_bstr(), name.as_bstr()), None));
        iter::once(own).chain(below).collect()
    }

    fn open(folder: &Path, path: &BStr, pinned: Option<ObjectId>) -> Result<Option<(Self, BTreeSet<BString>)>, SourceError> {
        if !fs_err::exists(folder.join(".git"))? {
            return Ok(None);
        }
        let repository = without_lfs(gix::open(folder)?)?.with_object_memory();
        let index = IndexPersistedOrInMemory::from(repository.index_or_empty()?);
        let checked_out = BuiltinSubmoduleStatus::new(repository.clone().into_sync(), gix::status::Submodule::Given { ignore: Ignore::Dirty, check_dirty: false })?;
        let Status { contents, files, repositories, mut folders } = Worktree { repository: &repository, index: &index, root: folder, prefix: BStr::new("") }.status(FastEq, checked_out)?;
        folders.insert(fs_err::canonicalize(repository.git_dir())?);
        let readings = Readings::default();
        let mut reader = Reader::new(&repository, &index, folder, &readings)?;
        let edited = files.into_iter().filter_map(|file| reader.is_smudged(&file).map(|is_smudged| (!is_smudged).then_some(file)).transpose()).collect::<Result<Vec<_>, _>>()?;

        let tree_of = |commit: ObjectId| Ok::<_, SourceError>(repository.find_object(commit)?.peel_to_tree()?.id);
        let head = repository.head()?.try_peel_to_id()?.map(|commit| tree_of(commit.detach())).transpose()?;
        let tree = pinned.map(tree_of).transpose()?.or(head).unwrap_or_else(|| ObjectId::empty_tree(repository.object_hash()));
        let staged = index_tree(&repository, &index)?;
        let is_whole = head == Some(staged) && contents.is_empty() && edited.is_empty() && repositories.values().all(Option::is_some);
        let listing = Some(&index).filter(|index| tree == staged && !index.is_sparse()).cloned();
        let committed = listing.map_or_else(|| repository.index_from_tree(&tree).map(IndexPersistedOrInMemory::from), Ok)?;
        let links = committed.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| entry.path(&committed).to_owned());
        let below = links.chain((!is_whole).then_some(repositories).into_iter().flat_map(BTreeMap::into_keys)).collect();
        let own = Self {
            path: path.to_owned(),
            tree: is_whole.then(|| (tree, repository.common_dir().join("objects"))).ok_or(Refusal::DirtySubmodule),
            indexes: iter::once(committed).chain((!is_whole).then_some(index)).collect(),
            untracked: edited.into_iter().filter(|file| file.tracked.is_none()).map(|file| file.path).collect(),
            folders,
        };
        Ok(Some((own, below)))
    }

    fn descendants(&self, outer: &BStr) -> impl Iterator<Item = Descendant> {
        let folder = relative_path(outer, self.path.as_bstr()).unwrap_or_default();
        let unlisted = self.indexes.is_empty().then(|| Descendant::Unlisted(folder.clone().into()));
        let tracked = self.indexes.iter().flat_map(|index| index.entries().iter().filter(|entry| !entry.mode.is_submodule() && !entry.mode.is_sparse()).map(move |entry| entry.path(index)));
        let files = tracked.chain(self.untracked.iter().map(|path| path.as_bstr()));
        unlisted.into_iter().chain(files.map(move |file| Descendant::File(child_path(folder.as_bstr(), file).into())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn contents(submodules: &[Submodule]) -> impl Iterator<Item = (BString, Result<Option<File>, Unavailable>)> {
    let is_below = |inner: &Submodule, outer: &Submodule| path_from_bytes(&inner.path).starts_with(path_from_bytes(&outer.path));
    let is_covered = move |submodule: &Submodule| submodules.iter().any(|outer| outer.tree.is_err() && outer.path != submodule.path && is_below(submodule, outer));
    submodules.iter().filter(move |submodule| !is_covered(submodule)).map(move |submodule| {
        let descendants = || submodules.iter().filter(|inner| is_below(inner, submodule)).flat_map(|inner| inner.descendants(submodule.path.as_bstr())).collect();
        let tree = submodule.tree.as_ref().map(|(id, _)| Some(File { kind: EntryKind::Tree, id: *id }));
        (submodule.path.clone(), tree.map_err(|reason| Unavailable { reason: *reason, descendants: descendants() }))
    })
}
