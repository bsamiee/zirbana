// --- [MODULES] -------------------------------------------------------------------------

mod reader;
mod submodules;
mod worktree;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gix::bstr::{self, BString, ByteSlice};
use gix::index::State;
use gix::index::entry::stat::Time;
use gix::index::entry::{Flags, Stage};
use gix::object::tree::EntryKind;
use gix::worktree::IndexPersistedOrInMemory;
use gix::{ObjectId, Repository};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use tokio::sync::OnceCell;

use crate::source::git::submodules::Submodule;
use crate::source::git::worktree::{Reading, Readings, StatAlone, Worktree, WorktreeFile};
use crate::source::snapshot::{Edit, File, Store, difference, edit_tree, find, reindex};
use crate::source::{Snapshot, SourceError, Unavailable, WorkingTree, archive, child_path, path_bytes, path_from_bytes, relative_path};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Baseline {
    rules: ObjectId,
    staged: ObjectId,
    readings: Readings,
    external: Vec<WorktreeFile>,
}

pub(super) struct Checkout {
    pub(super) repository: Repository,
    pub(super) index: IndexPersistedOrInMemory,
    pub(super) tree: Option<ObjectId> = None,
    pub(super) refusals: BTreeMap<BString, Unavailable> = BTreeMap::new(),
    pub(super) folders: BTreeSet<PathBuf> = BTreeSet::new(),
    pub(super) store: Option<Store> = None,
}

impl Checkout {
    pub(super) fn discover(folder: &Path) -> Result<Self, SourceError> {
        let discovered = match gix::discover(folder) {
            Err(error) if error.is_not_found() => None,
            discovered => Some(discovered?).filter(|repository| repository.workdir().is_some()),
        };
        let Some(repository) = discovered else {
            let store = Store::create(gix::hash::Kind::default())?;
            let mut repository = store.repository();
            repository.set_workdir(folder.to_path_buf())?;
            let index = repository.index_or_empty()?.into();
            return Ok(Self { repository, index, store: Some(store), .. });
        };
        let index = repository.index_or_empty()?.into();
        let refusals = archive::refusals(&repository)?;
        let folders = BTreeSet::from([fs_err::canonicalize(repository.git_dir())?]);
        Ok(Self { repository, index, refusals, folders, .. })
    }

    pub(super) fn capture(self, folder: &Path, earlier: Option<&WorkingTree>) -> Result<WorkingTree, SourceError> {
        let settled = settled()?;
        let Self { repository, index, tree: committed, refusals: unavailable, folders, store: own } = self;
        let mut repository = without_lfs(repository)?;
        let root = repository.workdir().map(fs_err::canonicalize).transpose()?.unwrap_or_default();
        let prefix = folder.strip_prefix(&root).map_or_default(path_bytes);
        let status = Worktree { repository: &repository, index: &index, root: &root, prefix: prefix.as_bstr() }.status(StatAlone, StatAlone)?;
        let submodules = Submodule::read_all(&repository, &root, status.repositories)?;
        let folders = folders.into_iter().chain(status.folders).chain(submodules.iter().flat_map(|submodule| submodule.folders.iter().cloned())).collect();

        let rules = conversion_rules(&repository, &index, folder, &folders)?;
        let store = store(&repository, own.as_ref(), &submodules, earlier)?;
        let earlier = earlier.filter(|earlier| earlier.baseline.rules == rules).cloned().unwrap_or_else(|| empty(store.clone(), rules));
        repository.objects = store.repository().objects;

        let worktree = Worktree { repository: &repository, index: &index, root: &root, prefix: prefix.as_bstr() };
        let files = worktree.read(&status.files, &earlier.baseline.readings, |reader, file| Ok(Some(Reading { file: file.clone(), content: Ok(reader.object(file)?) })))?;
        let contents = status.contents.into_iter().chain(files.iter().map(Reading::content)).chain(submodules::contents(&submodules));
        let contents = contents.chain(unavailable.into_iter().map(|(path, refusal)| (path, Err(refusal))));
        let (staged, mut refusals) = stage(worktree, committed, contents)?;

        let pending = unresolved(worktree, &earlier.baseline, staged)?;
        let external = worktree.read(&pending, &earlier.baseline.readings, |reader, file| Ok(reader.resolve(file)?.map(|content| Reading { file: file.clone(), content })))?;
        let (tree, refused) = apply(&repository, staged, external.iter().map(Reading::content))?;
        refusals.extend(refused);

        let listing = reindex(&repository, &earlier.files, earlier.source.tree, tree)?;
        let readings = Readings::new(settled, files.iter().chain(&external));
        let baseline = Baseline { rules, staged, readings, external: external.into_iter().map(|reading| reading.file).collect() };
        Ok(WorkingTree {
            source: Snapshot { tree, store },
            files: Arc::new(listing),
            refusals: Arc::new(refusals),
            folders: Arc::new(folders),
            baseline: Arc::new(baseline),
            manifests: OnceCell::new(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BASELINES]

fn settled() -> Result<Time, SourceError> {
    const COARSEST_FILE_TIME: SignedDuration = SignedDuration::from_secs(2);
    let settled = SystemTime::try_from(Timestamp::now() - COARSEST_FILE_TIME).map_err(io::Error::other)?;
    Ok(Time::try_from(settled).map_err(io::Error::other)?)
}

fn conversion_rules(repository: &Repository, index: &State, folder: &Path, folders: &BTreeSet<PathBuf>) -> Result<ObjectId, SourceError> {
    const ATTRIBUTES: &str = ".gitattributes";
    let shared = repository.attribute_global_paths()?.into_iter().chain([repository.common_dir().join("info/attributes")]);
    let files = shared.chain(folders.iter().map(|folder| folder.join(ATTRIBUTES))).filter_map(|file| Some([path_bytes(&file), fs_err::read(&file).ok()?.into()]));
    let indexed = index.entries().iter().filter(|entry| path_from_bytes(entry.path(index)).ends_with(ATTRIBUTES)).map(|entry| [entry.path(index).to_owned(), entry.id.as_slice().into()]);
    let settings = [path_bytes(folder), repository.config_snapshot().plumbing().to_bstring()];
    Ok(gix::objs::compute_hash(repository.object_hash(), gix::objs::Kind::Blob, &bstr::join("\0", settings.into_iter().chain(files.chain(indexed).flatten())))?)
}

fn store(repository: &Repository, own: Option<&Store>, submodules: &[Submodule], earlier: Option<&WorkingTree>) -> Result<Store, SourceError> {
    let shared = earlier.map(|earlier| &earlier.source).filter(|source| source.tree.kind() == repository.object_hash()).map(|source| &source.store);
    let store = shared.or(own).cloned().map_or_else(|| Store::create(repository.object_hash()), Ok)?;
    let databases = submodules.iter().filter_map(|submodule| submodule.tree.as_ref().ok()).map(|(_, database)| database.clone());
    store.link(own.is_none().then(|| repository.common_dir().join("objects")).into_iter().chain(databases))
}

fn empty(store: Store, rules: ObjectId) -> WorkingTree {
    let tree = ObjectId::empty_tree(rules.kind());
    WorkingTree {
        source: Snapshot { tree, store },
        files: Arc::new(State::new(rules.kind())),
        refusals: Arc::default(),
        folders: Arc::default(),
        baseline: Arc::new(Baseline { rules, staged: tree, readings: Readings::default(), external: Vec::new() }),
        manifests: OnceCell::new(),
    }
}

// --- [TREES]

fn stage(
    Worktree { repository, index, prefix, .. }: Worktree<'_>,
    committed: Option<ObjectId>,
    contents: impl Iterator<Item = (BString, Result<Option<File>, Unavailable>)>,
) -> Result<(ObjectId, BTreeMap<BString, Unavailable>), SourceError> {
    let indexed = committed.map_or_else(|| index_tree(repository, index), Ok)?;
    let folder = find(repository, indexed, path_from_bytes(prefix))?.filter(|entry| entry.kind == EntryKind::Tree);
    let contents = contents.filter_map(|(path, content)| Some((relative_path(prefix, path.as_bstr())?, content)));
    apply(repository, folder.map_or_else(|| ObjectId::empty_tree(repository.object_hash()), |folder| folder.id), contents)
}

fn unresolved(Worktree { repository, prefix, .. }: Worktree<'_>, earlier: &Baseline, staged: ObjectId) -> Result<Vec<WorktreeFile>, SourceError> {
    let changed = difference(repository, earlier.staged, staged)?;
    let unchanged = earlier.external.iter().filter(|file| !changed.contains_key(&file.name)).cloned();
    let edited = changed.iter().filter(|(_, (edit, _))| *edit != Edit::Removed);
    let edited = edited.map(|(name, (_, file))| WorktreeFile { path: child_path(prefix, name.as_bstr()), name: name.clone(), tracked: Some(*file) });
    Ok(unchanged.chain(edited).collect())
}

fn apply(repository: &Repository, tree: ObjectId, contents: impl Iterator<Item = (BString, Result<Option<File>, Unavailable>)>) -> Result<(ObjectId, BTreeMap<BString, Unavailable>), SourceError> {
    let (files, refusals): (Vec<_>, BTreeMap<_, _>) = contents.partition_map(|(path, content)| match content {
        Ok(file) => Either::Left((path, file)),
        Err(refusal) => Either::Right((path, refusal)),
    });
    let refused = refusals.keys().map(|path| (path.as_bstr(), None));
    Ok((edit_tree(repository, tree, files.iter().map(|(path, file)| (path.as_bstr(), *file)).chain(refused))?, refusals))
}

fn index_tree(repository: &Repository, index: &State) -> Result<ObjectId, SourceError> {
    if let Some(cached) = index.tree().filter(|cached| cached.num_entries.is_some()) {
        return Ok(cached.id);
    }
    let staged = index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
    let staged = staged.filter_map(|entry| Some((entry.path(index).trim_end_with(|end| end == '/').as_bstr(), Some(File::indexed(entry)?))));
    edit_tree(repository, ObjectId::empty_tree(repository.object_hash()), staged)
}

// --- [REPOSITORIES]

fn without_lfs(mut repository: Repository) -> Result<Repository, SourceError> {
    let mut config = repository.config_snapshot_mut();
    iter::from_fn(|| config.remove_section("filter", "lfs")).for_each(drop);
    config.commit()?;
    Ok(repository)
}
