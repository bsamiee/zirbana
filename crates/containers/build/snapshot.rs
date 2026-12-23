use core::iter;
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::FileType;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf, StripPrefixError};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use futures::{StreamExt, stream};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::config::tree::Core;
use gix::date::parse::TimeBuf;
use gix::diff::index::Action;
use gix::index::entry::Stage;
use gix::object::tree::EntryKind;
use gix::object::tree::diff::ChangeDetached;
use gix::objs::tree::EntryRef;
use gix::progress::Discard;
use gix::refs::transaction::PreviousValue;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::submodule::Status;
use gix::submodule::config::Ignore;
use gix::traverse::tree::{Recorder, Visit};
use gix::url::Scheme;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::task;

use crate::errors::{ImageError, SnapshotRefusal};
use crate::closure;

// --- [CONSTANTS] -----------------------------------------------------------------------

const SNAPSHOTS: &str = "refs/zirbana/snapshots/";

pub(crate) fn build_ref(commit: ObjectId) -> String { format!("{SNAPSHOTS}commits/{commit}") }

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Snapshot {
    pub tree: ObjectId,
    pub commit: ObjectId,
    pub revision: Option<ObjectId>,
    pub epoch: Timestamp,
    pub entered: BTreeMap<BString, ChangedPath>,
    pub submodules: bool,
    pub prefix: PathBuf,
    pub repository: PathBuf,
    pub(crate) storage: Option<Arc<TempDir>>,
}

#[derive(Debug)]
pub struct WorkingTree {
    tree: ObjectId,
    project: ObjectId,
    revision: Option<ObjectId>,
    prefix: PathBuf,
    checkout: PathBuf,
    repository: Arc<TempDir>,
    refused: Vec<(BString, SnapshotRefusal)>,
    closure_files: tokio::sync::OnceCell<BTreeMap<String, Vec<u8>>>,
    references: Arc<Mutex<()>>,
}

struct Captured {
    tree: ObjectId,
    head: ObjectId,
    revision: Option<ObjectId>,
    working: Option<ObjectId>,
    entered: BTreeMap<BString, ChangedPath>,
    refused: Vec<(BString, SnapshotRefusal)>,
    prefix: PathBuf,
    patterns: Vec<BString>,
}

pub(crate) struct TreeEntries<F> {
    pub(crate) paths: Recorder,
    pub(crate) observe: F,
}

impl<F> Visit for TreeEntries<F>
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

impl WorkingTree {
    #[must_use]
    pub fn identity(&self) -> (ObjectId, &Path) { (self.project, &self.prefix) }

    #[must_use]
    pub const fn revision(&self) -> Option<ObjectId> { self.revision }

    pub async fn capture(cache: &Path, folder: &Path) -> Result<Self, NEVec<ImageError>> {
        capture(cache, folder, Vec::new(), overlay, |repo, Captured { tree, prefix, refused, revision, .. }, repository, _| {
            let project = if prefix.as_os_str().is_empty() {
                tree
            } else {
                repo.find_tree(tree)?.lookup_entry_by_path(&prefix)?.filter(|entry| entry.mode().is_tree()).map_or_else(|| ObjectId::empty_tree(repo.object_hash()), |entry| entry.object_id())
            };
            Ok(Ok(Self { tree, project, revision, prefix, checkout: repo.git_dir().to_owned(), repository, refused, closure_files: tokio::sync::OnceCell::new(), references: Arc::default() }))
        })
        .await
    }

    pub async fn closure_files(&self) -> Result<&BTreeMap<String, Vec<u8>>, ImageError> { self.closure_files.get_or_try_init(|| self.read_closure_files()).await }

    async fn read_closure_files(&self) -> Result<BTreeMap<String, Vec<u8>>, ImageError> {
        let (location, project) = (self.repository.clone(), self.project);
        task::spawn_blocking(move || -> Result<_, ImageError> {
            let repository = gix::open(location.path())?;
            let mut inputs = BTreeMap::new();
            let mut failure = None;
            let observe = |path: &BStr, entry: &EntryRef<'_>| {
                let directory = entry.mode.is_tree();
                match path.to_str().ok().filter(|text| (directory || entry.mode.is_blob()) && closure::reads(Path::new(text), directory)) {
                    Some(text) => {
                        let input = (!directory).then(|| repository.find_blob(entry.oid.to_owned()).map(|mut contents| contents.take_data())).transpose();
                        match input {
                            Ok(bytes) => {
                                inputs.insert(text.to_owned(), bytes.unwrap_or_default());
                                ControlFlow::Continue(true)
                            }
                            Err(error) => {
                                failure = Some(ImageError::from(error));
                                ControlFlow::Break(())
                            }
                        }
                    }
                    None => ControlFlow::Continue(true),
                }
            };
            repository.find_tree(project)?.traverse().depthfirst(&mut TreeEntries { paths: Recorder::default(), observe })?;
            failure.map_or(Ok(inputs), Err)
        })
        .await
        .map_err(io::Error::from)?
    }

    pub async fn scoped(&self, inputs: BTreeSet<PathBuf>) -> Result<Snapshot, NEVec<ImageError>> {
        let (directory, prefix, tree) = (self.repository.clone(), self.prefix.clone(), self.tree);
        let inputs = inputs
            .into_iter()
            .map(|path| match path.normalize_lexically() {
                Ok(normal) if normal.is_relative() => Ok(normal.components().filter(|&part| part != std::path::Component::CurDir).collect::<PathBuf>()),
                Ok(_) | Err(_) => Err(ImageError::Escapes { path }),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let whole = inputs.contains(Path::new(""));
        let paths = inputs
            .iter()
            .filter(|input| !input.ancestors().skip(1).any(|above| inputs.contains(above)))
            .map(|input| prefix.components().chain(input.components()).collect::<PathBuf>())
            .collect::<Vec<_>>();
        let refused = self
            .refused
            .iter()
            .filter(|(path, _)| {
                let path = Path::new(OsStr::from_bytes(path));
                paths.iter().any(|input| path.starts_with(input))
            })
            .cloned()
            .collect();
        NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(ImageError::Unsnapped { refused }))?;
        let checkout = self.checkout.clone();
        let references = self.references.clone();
        let runtime = Handle::current();
        let scoped = task::spawn_blocking(move || -> Result<Result<Snapshot, NEVec<ImageError>>, ImageError> {
            let mut repository = gix::open(&checkout)?;
            let publish = gix::open(directory.path())?;
            repository.objects = publish.objects.clone();
            let source = repository.find_tree(tree)?;
            let selected_tree = if whole && prefix.as_os_str().is_empty() {
                tree
            } else {
                let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
                for path in paths {
                    let entry = source.lookup_entry_by_path(&path)?.ok_or_else(|| ImageError::MissingInput { path: path.clone() })?;
                    selected.upsert(path.as_os_str().as_bytes().as_bstr(), entry.mode().kind(), entry.object_id())?;
                }
                selected.write()?.detach()
            };
            let mut submodules = false;
            let observe = |_: &BStr, entry: &EntryRef<'_>| {
                submodules = entry.mode.is_commit();
                if submodules { ControlFlow::Break(()) } else { ControlFlow::Continue(true) }
            };
            repository.find_tree(selected_tree)?.traverse().depthfirst(&mut TreeEntries { paths: Recorder::default().track_location(None), observe })?;
            let tree = match (submodules && selected_tree != tree).then(|| source.lookup_entry_by_path(".gitmodules")).transpose()?.flatten().filter(|entry| entry.mode().is_blob()) {
                Some(modules) => {
                    let mut with_modules = repository.edit_tree(selected_tree)?;
                    with_modules.upsert(b".gitmodules".as_bstr(), modules.mode().kind(), modules.object_id())?;
                    with_modules.write()?.detach()
                }
                None => selected_tree,
            };
            if submodules {
                let (_, failed) = reachable_submodules(&repository, tree, |_| true, &runtime, Vec::new())?;
                if let Some(failed) = NEVec::try_from_vec(failed) {
                    return Ok(Err(failed));
                }
            }
            let signature = gix::actor::Signature { name: env!("CARGO_PKG_NAME").into(), email: "build@zirbana.invalid".into(), time: gix::date::Time::default() };
            let mut date = TimeBuf::default();
            let signer = signature.to_ref(&mut date);
            let commit = publish.new_commit_as(signer, signer, "Application build inputs", tree, iter::empty::<ObjectId>())?.id;
            let reference = build_ref(commit);
            {
                let _held = references.lock().unwrap_or_else(PoisonError::into_inner);
                if publish.try_find_reference(&reference)?.is_none() {
                    publish.reference(reference.as_str(), commit, PreviousValue::Any, "application build inputs")?;
                }
            }
            Ok(Ok(Snapshot {
                tree,
                commit,
                revision: None,
                epoch: Timestamp::UNIX_EPOCH,
                entered: BTreeMap::new(),
                submodules,
                prefix,
                repository: directory.path().to_owned(),
                storage: Some(directory),
            }))
        })
        .await
        .map_err(io::Error::from)
        .map_err(ImageError::from)?;
        scoped?
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedPath {
    Blob { size: u64 },
    Commit { id: ObjectId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Standing,
    Gone,
    Staging { modified: Timestamp },
}

impl Entry {
    pub fn read(path: &Path, standing: Option<bool>) -> Result<Self, ImageError> {
        match standing {
            Some(true) => Ok(Self::Standing),
            Some(false) => Ok(Self::Gone),
            None => {
                let modified = fs_err::symlink_metadata(path)?.modified()?;
                Timestamp::try_from(modified).map(|modified| Self::Staging { modified }).map_err(|source| ImageError::Modified { file: path.to_owned(), source })
            }
        }
    }

    #[must_use]
    pub fn ended(self, now: Timestamp, retention: SignedDuration) -> bool {
        match self {
            Self::Standing => false,
            Self::Gone => true,
            Self::Staging { modified } => now.duration_since(modified) > retention,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn snapshot(cache: &Path, folder: &Path, pathspecs: Vec<String>) -> Result<Snapshot, NEVec<ImageError>> {
    capture(
        cache,
        folder,
        pathspecs,
        |_| Ok(()),
        |mut repo, Captured { tree, head, revision, working, entered, refused, prefix, patterns }, (), handle| {
            let (submodules, failures) = {
                let index = repo.index_or_empty()?;
                let mut pathspec = repo.pathspec(false, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
                reachable_submodules(&repo, tree, |path| pathspec.is_included(path, Some(true)), handle, refused)?
            };
            if let Some(failures) = NEVec::try_from_vec(failures) {
                return Ok(Err(failures));
            }
            let commit = name_snapshot(&mut repo, tree, head, revision, working)?;
            let dated = revision.unwrap_or(commit);
            let epoch = Timestamp::from_second(repo.find_commit(dated)?.time()?.seconds).map_err(|source| ImageError::Dated { commit: dated, source })?;
            Ok(Ok(Snapshot { tree, commit, revision, epoch, entered, submodules, prefix, repository: repo.common_dir().to_owned(), storage: None }))
        },
    )
    .await
}

async fn capture<T: Send + 'static, S>(
    cache: &Path,
    folder: &Path,
    pathspecs: Vec<String>,
    prepare: impl FnOnce(&mut Repository) -> Result<S, ImageError> + Send + 'static,
    finish: impl FnOnce(Repository, Captured, S, &Handle) -> Result<Result<T, NEVec<ImageError>>, ImageError> + Send + 'static,
) -> Result<T, NEVec<ImageError>> {
    fn read_change(repo: &Repository, kind: EntryKind, id: ObjectId) -> Result<ChangedPath, gix::Error> {
        match kind {
            EntryKind::Commit => Ok(ChangedPath::Commit { id }),
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link | EntryKind::Tree => Ok(ChangedPath::Blob { size: repo.find_header(id)?.size() }),
        }
    }
    async fn ask_jujutsu(root: &Path) -> Result<(ObjectId, Vec<(BString, SnapshotRefusal)>, PathBuf), ImageError> {
        let said = async |arguments: &[&str]| {
            let (command, output) = run(Command::new("jj").arg("--repository").arg(root).args(arguments)).await?;
            if output.status.success() { Ok(output.stdout) } else { Err(ImageError::from_status(command, output.status, &output.stderr)) }
        };
        let working = said(&["log", "--revisions", "@", "--no-graph", "--template", r#"commit_id ++ conflicted_files().map(|file| "\0" ++ file.path()).join("")"#]).await?;
        let store = said(&["--ignore-working-copy", "git", "root"]).await?;
        let (commit, conflicted) = match working.split_once_str("\0") {
            Some((commit, paths)) => (commit, paths.split(|&byte| byte == 0).map(|path| (BString::from(path), SnapshotRefusal::Conflicted)).collect()),
            None => (working.as_slice(), Vec::new()),
        };
        Ok((ObjectId::from_hex(commit.trim_ascii())?, conflicted, root.join(OsStr::from_bytes(store.trim_ascii_end()))))
    }
    fn discover(folder: &Path, keeping: &Path) -> Result<(Repository, PathBuf), ImageError> {
        let found = match gix::discover(folder) {
            Err(error) if error.is_not_found() => Ok(None),
            discovered => discovered.map(Some),
        }?;
        let root = found.as_ref().and_then(Repository::workdir).map(fs_err::canonicalize).transpose()?;
        match (found, root.as_deref().map(|top| folder.strip_prefix(top))) {
            (Some(repo), Some(Ok(within))) => Ok((repo, within.to_owned())),
            (Some(_), Some(Err(StripPrefixError { .. })) | None) | (None, _) => Ok((open_kept(folder, keeping)?, PathBuf::new())),
        }
    }
    fn open_kept(folder: &Path, keeping: &Path) -> Result<Repository, ImageError> {
        (!fs_err::exists(keeping)?)
            .then(|| -> Result<(), ImageError> {
                let parent = keeping.parent().unwrap_or(keeping);
                fs_err::create_dir_all(parent)?;
                let staged = tempfile::tempdir_in(parent)?;
                let file = gix::init_bare(&staged)?.common_dir().join("config");
                let mut config = gix::config::File::from_path_no_includes(file.clone(), gix::config::Source::Local)?;
                config.set_raw_value(Core::BARE, "false")?;
                config.set_raw_value(Core::WORKTREE, folder.as_os_str().as_bytes().as_bstr())?;
                zirbana_filesystem::replace(&file, fs_err::metadata(&file)?.permissions().mode(), config.to_bstring().as_slice())?;
                match fs_err::rename(&staged, keeping) {
                    Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::AlreadyExists) => Ok(()),
                    renamed => Ok(renamed?),
                }
            })
            .transpose()?;
        Ok(gix::open(keeping)?)
    }
    fn write_worktree(
        repo: &Repository,
        index: &gix::worktree::Index,
        pathspec: &mut gix::Pathspec<'_>,
        patterns: Vec<BString>,
        head: ObjectId,
        modules: &BTreeMap<BString, gix::Submodule<'_>>,
    ) -> Result<(ObjectId, BTreeMap<BString, ChangedPath>, Vec<(BString, SnapshotRefusal)>), ImageError> {
        let mut attributes = repo.attributes_only(index, Source::WorktreeThenIdMapping)?;
        let mut filter = attributes.selected_attribute_matches(["filter"]);
        let mut stored = |path: &BStr| {
            let lfs = |matched: gix::attrs::search::Match<'_>| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into());
            Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(lfs))
        };
        let unbuilt = index.entries().iter().map(|entry| {
            let path = entry.path(index);
            let reason = match (pathspec.is_included(path, Some(entry.mode.is_submodule())), entry.stage()) {
                (true, _) => stored(path)?.then_some(SnapshotRefusal::Stored),
                (false, Stage::Unconflicted) => None,
                (false, Stage::Base | Stage::Ours | Stage::Theirs) => Some(SnapshotRefusal::Unmerged),
            };
            Ok::<_, gix::Error>(reason.map(|reason| (path.to_owned(), reason)))
        });
        let mut refused = unbuilt.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        refused.dedup();
        let mut editor = repo.edit_tree(head)?;
        let mut entered = BTreeMap::new();
        repo.tree_index_status(&head, index, None, TrackRenames::Disabled, |change, _, _| {
            if let Some((location, _, mode, id)) = change.rhs_fields() {
                let kind = mode.to_tree_entry_mode().map_or(EntryKind::Blob, EntryKind::from);
                editor.upsert(location, kind, id)?;
                entered.insert(location.to_owned(), read_change(repo, kind, id.to_owned())?);
            } else {
                editor.remove(change.location())?;
            }
            Ok(Action::Continue(()))
        })?;
        let capabilities = repo.filesystem_options()?;
        let moded = |kind, entry: Option<gix::index::entry::Mode>| {
            let tracked = entry.and_then(|mode| mode.to_tree_entry_mode()).map(EntryKind::from);
            match (kind, tracked) {
                (EntryKind::Blob, Some(EntryKind::Link)) if !capabilities.symlink => EntryKind::Link,
                (EntryKind::Blob | EntryKind::BlobExecutable, tracked) if !capabilities.executable_bit => tracked.filter(|&mode| mode == EntryKind::BlobExecutable).unwrap_or(EntryKind::Blob),
                (kind, _) => kind,
            }
        };
        let ignored = modules.iter().filter_map(|(path, module)| module.ignore().map(|ignore| matches!(ignore, Some(Ignore::All)).then_some(path)).transpose()).collect::<Result<BTreeSet<_>, _>>()?;
        let mut pipeline = gix::filter::Pipeline::new(repo, repo.attributes_only(index, Source::WorktreeThenIdMapping)?.detach())?;
        let submodules = gix::status::Submodule::Given { ignore: Ignore::None, check_dirty: false };
        let mut status = repo
            .status(Discard)?
            .index(gix::worktree::IndexPersistedOrInMemory::Persisted(index.clone()))
            .untracked_files(UntrackedFiles::Files)
            .index_worktree_submodules(submodules)
            .index_worktree_rewrites(None)
            .into_index_worktree_iter(patterns)?;
        status.try_for_each(|item| -> Result<(), ImageError> {
            let update = match item? {
                Item::Modification {
                    entry: _,
                    entry_index: _,
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(Status { state: _, index_id: _, checked_out_head_id: Some(id), changes })),
                } if changes.as_ref().is_none_or(Vec::is_empty) && !ignored.contains(&rela_path) => {
                    editor.upsert(&rela_path, EntryKind::Commit, id)?;
                    entered.insert(rela_path, ChangedPath::Commit { id });
                    None
                }
                Item::Modification {
                    entry: _,
                    entry_index: _,
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(Status { state: _, index_id: _, checked_out_head_id, changes })),
                } if checked_out_head_id.is_none() || changes.as_ref().is_some_and(|listed| !listed.is_empty()) => {
                    refused.push((rela_path, SnapshotRefusal::Unclean));
                    None
                }
                Item::Modification {
                    entry,
                    entry_index: _,
                    rela_path,
                    status:
                        EntryStatus::Change(Change::Removed | Change::Modification { executable_bit_changed: _, content_change: _, set_entry_stat_size_zero: _ } | Change::Type { worktree_mode: _ })
                        | EntryStatus::IntentToAdd
                        | EntryStatus::Conflict { summary: _, entries: _ },
                } => Some((rela_path, Some(entry.mode))),
                Item::DirectoryContents { entry, collapsed_directory_status: _ } if entry.status == gix::dir::entry::Status::Untracked => Some((entry.rela_path, None)),
                Item::Modification { entry: _, entry_index: _, rela_path: _, status: EntryStatus::NeedsUpdate(_) | EntryStatus::Change(Change::SubmoduleModification(_)) }
                | Item::DirectoryContents { entry: _, collapsed_directory_status: _ }
                | Item::Rewrite { source: _, dirwalk_entry: _, dirwalk_entry_collapsed_directory_status: _, dirwalk_entry_id: _, similarity: _, copy: _ } => None,
            };
            match update {
                None => Ok(()),
                Some((path, entry)) if stored(path.as_bstr())? => {
                    refused.extend(entry.is_none().then_some((path, SnapshotRefusal::Stored)));
                    Ok(())
                }
                Some((path, entry)) => {
                    if let Some((id, kind, _)) = pipeline.worktree_file_to_object(path.as_ref(), index)? {
                        editor.upsert(&path, moded(kind, entry), id)?;
                        entered.insert(path, read_change(repo, kind, id)?);
                    } else {
                        if editor.get(&path).is_none_or(|existing| !existing.mode().is_tree()) {
                            editor.remove(&path)?;
                        }
                        entered.remove(&path);
                    }
                    Ok(())
                }
            }
        })?;
        Ok((editor.write()?.detach(), entered, refused))
    }
    fn read_working_copy(repo: &Repository, head: ObjectId, working: ObjectId) -> Result<(ObjectId, BTreeMap<BString, ChangedPath>), ImageError> {
        let tree = repo.find_commit(working)?.tree_id()?.detach();
        let changes = repo.diff_tree_to_tree(&repo.find_tree(head)?, &repo.find_tree(tree)?, gix::diff::Options::default())?;
        let entered = changes.into_iter().filter_map(|change| match change {
            ChangeDetached::Addition { location, relation: _, entry_mode, id } | ChangeDetached::Modification { location, previous_entry_mode: _, previous_id: _, entry_mode, id } =>
                entry_mode.is_no_tree().then_some((location, entry_mode.kind(), id)),
            ChangeDetached::Deletion { location: _, relation: _, entry_mode: _, id: _ }
            | ChangeDetached::Rewrite { source_location: _, source_entry_mode: _, source_relation: _, source_id: _, similarity: _, entry_mode: _, id: _, location: _, relation: _, copy: _ } => None,
        });
        let recorded = entered.map(|(location, kind, id)| Ok((location, read_change(repo, kind, id)?)));
        Ok((tree, recorded.collect::<Result<_, gix::Error>>()?))
    }
    fn take<S>(folder: &Path, keeping: &Path, pathspecs: &[String], handle: &Handle, prepare: impl FnOnce(&mut Repository) -> Result<S, ImageError>) -> Result<(Repository, Captured, S), ImageError> {
        let workspace = folder.ancestors().find_map(|root| match (fs_err::metadata(root.join(".jj")), folder.strip_prefix(root)) {
            (Ok(found), Ok(within)) if found.is_dir() => Some(Ok(Some((root, within)))),
            (Err(absent), within) if absent.kind() == io::ErrorKind::NotFound => match within.is_ok().then(|| fs_err::symlink_metadata(root.join(".git"))) {
                Some(Ok(_)) => Some(Ok(None)),
                Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => Some(Err(error)),
                Some(Err(_)) | None => None,
            },
            (Err(error), _) => Some(Err(error)),
            (Ok(_), Ok(_) | Err(StripPrefixError { .. })) => None,
        });
        let said = workspace.transpose()?.flatten().map(|(root, within)| handle.block_on(ask_jujutsu(root)).map(|answer| (within, answer))).transpose()?;
        let (mut repo, prefix, working, conflicted) = match said {
            Some((within, (working, conflicted, store))) => (gix::open(store)?, within.to_owned(), Some(working), conflicted),
            None => discover(folder, keeping).map(|(repo, within)| (repo, within, None, Vec::new()))?,
        };
        let storage = prepare(&mut repo)?;
        let revision = match working {
            Some(working) => repo.find_commit(working)?.parent_ids().next().map(gix::Id::detach),
            None => repo.head()?.try_peel_to_id()?.map(gix::Id::detach),
        };
        let head = revision.map(|parent| repo.find_commit(parent).and_then(|commit| commit.tree_id()).map(gix::Id::detach)).transpose()?.unwrap_or_else(|| ObjectId::empty_tree(repo.object_hash()));
        let whole = (pathspecs.is_empty() && !prefix.as_path().is_empty()).then_some(prefix.as_path());
        let scoped = iter::chain(whole.map(Path::to_path_buf), pathspecs.iter().map(|pathspec| prefix.join(pathspec)));
        let patterns = scoped.map(|path| BString::from([b":(top)".as_slice(), path.as_os_str().as_bytes()].concat())).collect::<Vec<_>>();
        let (tree, entered, refused) = match working {
            Some(working) => read_working_copy(&repo, head, working).map(|(tree, entered)| (tree, entered, conflicted))?,
            None => {
                let index = repo.index_or_empty()?;
                let mut pathspec = repo.pathspec(false, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
                let modules = map_submodules(&repo)?;
                write_worktree(&repo, &index, &mut pathspec, patterns.clone(), head, &modules)?
            }
        };
        Ok((repo, Captured { tree, head, revision, working, entered, refused, prefix, patterns }, storage))
    }
    let folder = fs_err::tokio::canonicalize(folder).await.map_err(ImageError::from)?;
    let keeping = cache.join(hex::encode(Hash::hash(folder.as_os_str().as_bytes())));
    let handle = Handle::current();
    let captured = task::spawn_blocking(move || {
        let (repo, captured, storage) = take(&folder, &keeping, &pathspecs, &handle, prepare)?;
        finish(repo, captured, storage, &handle)
    })
    .await
    .map_err(io::Error::from)
    .map_err(ImageError::from)?;
    captured?
}

fn overlay(source: &mut Repository) -> Result<Arc<TempDir>, ImageError> {
    let storage = tempfile::tempdir()?;
    let options = gix::create::Options { object_hash: Some(source.object_hash()), ..gix::create::Options::default() };
    let staged = gix::ThreadSafeRepository::init(storage.path(), gix::create::Kind::Bare, options)?;
    let objects = fs_err::canonicalize(source.common_dir().join("objects"))?;
    let alternate = gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr());
    let alternates = staged.objects_dir().join("info/alternates");
    fs_err::write(alternates, [alternate.as_ref().as_bytes(), b"\n"].concat())?;
    source.objects = gix::open(storage.path())?.objects;
    Ok(Arc::new(storage))
}

fn map_submodules(repo: &Repository) -> Result<BTreeMap<BString, gix::Submodule<'_>>, gix::Error> { repo.submodules()?.into_iter().flatten().map(|module| Ok((module.path()?, module))).collect() }

fn reachable_submodules(
    repo: &Repository,
    tree: ObjectId,
    includes: impl FnMut(&BStr) -> bool,
    handle: &Handle,
    refused: Vec<(BString, SnapshotRefusal)>,
) -> Result<(bool, Vec<ImageError>), ImageError> {
    let modules = map_submodules(repo)?;
    let (submodules, unreached, remotes) = link_submodules(repo, tree, includes, &modules)?;
    let parallelism = std::thread::available_parallelism()?;
    let answers =
        handle.block_on(stream::iter(remotes).map(async |(remote, paths)| ask_remote(remote.as_bstr()).await.map(|reaches| (paths, reaches))).buffered(parallelism.get()).collect::<Vec<_>>());
    let (answered, failed) = answers.into_iter().partition_result::<Vec<_>, Vec<_>, _, _>();
    let unanswered = answered.into_iter().filter(|&(_, reaches)| !reaches).flat_map(|(paths, _)| paths).map(|path| (path, SnapshotRefusal::Unreached));
    let unsnapped = NEVec::try_from_vec(iter::chain(refused, unreached).chain(unanswered).collect()).map(|held| ImageError::Unsnapped { refused: held });
    Ok((submodules, iter::chain(unsnapped, failed).collect()))
}

fn link_submodules(
    repo: &Repository,
    tree: ObjectId,
    mut includes: impl FnMut(&BStr) -> bool,
    modules: &BTreeMap<BString, gix::Submodule<'_>>,
) -> Result<(bool, Vec<(BString, SnapshotRefusal)>, BTreeMap<BString, Vec<BString>>), ImageError> {
    fn list_gitlinks(
        repository: &Repository,
        tree: ObjectId,
        modules: &BTreeMap<BString, gix::Submodule<'_>>,
    ) -> Result<Vec<(BString, Result<gix::Url, SnapshotRefusal>, Option<Repository>, ObjectId)>, gix::Error> {
        let held = repository.find_tree(tree)?;
        if let Some(object) = held.find_entry(".gitmodules").filter(|entry| entry.mode().is_blob()).map(|entry| entry.object()).transpose()? {
            let file = gix::submodule::File::from_bytes(&object.data, None::<PathBuf>, &gix::config::File::default())?;
            let located = |name: &BStr| match file.config().string_by("submodule", Some(name), "url") {
                Some(written) if written.contains(&0) => Ok(Err(SnapshotRefusal::Nul)),
                Some(_) | None => file.url(name).map(Ok),
            };
            let gitlinks = file.names().map(|name| {
                let path = file.path(name)?;
                let gitlink = held.lookup_entry(path.split(|&byte| byte == b'/'))?.filter(|entry| entry.mode().is_commit());
                gitlink.map(|entry| Ok::<_, gix::Error>((path.clone(), located(name)?, modules.get(&path).map(gix::Submodule::open).transpose()?.flatten(), entry.object_id()))).transpose()
            });
            gitlinks.filter_map(Result::transpose).collect()
        } else {
            Ok(Vec::new())
        }
    }
    let top = list_gitlinks(repo, tree, modules)?.into_iter().filter(|(path, _, _, _)| includes(path.as_bstr()));
    let mut pending = top.map(|(path, address, opened, gitlink)| (path, address, opened, gitlink, None, HashSet::new())).collect::<VecDeque<_>>();
    let submodules = !pending.is_empty();
    let mut links = iter::from_fn(|| {
        let (path, address, opened, gitlink, base, mut parents) = pending.pop_front()?;
        let link: Result<_, gix::Error> = try {
            let relative = address.as_ref().ok().filter(|url| matches!(url.scheme, Scheme::File) && Path::new(OsStr::from_bytes(&url.path)).is_relative());
            let resolved = base.zip(relative).map(|(superproject, url): (gix::Url, _)| {
                url::Url::parse(&format!("{}/", superproject.to_bstring().to_str_lossy().trim_end_matches('/'))).and_then(|parent| parent.join(&url.path.to_str_lossy()))
            });
            let reached = match (address, resolved) {
                (Err(reason), _) => Err(reason),
                (Ok(address), _) if matches!(address.scheme, Scheme::Http | Scheme::Https | Scheme::Git) => Ok(address),
                (Ok(_), Some(Ok(joined))) => Ok(gix::url::parse(joined.as_str())?),
                (Ok(_), Some(Err(source))) => Err(SnapshotRefusal::Unresolved(source)),
                (Ok(_), None) => Err(SnapshotRefusal::Unreached),
            };
            let nested = opened.filter(|_| reached.as_ref().is_ok_and(|remote| parents.insert((remote.to_bstring(), gitlink))));
            let object = nested.as_ref().map(|checkout| checkout.try_find_object(gitlink)).transpose()?.flatten();
            let children = match (&reached, nested.as_ref(), object) {
                (Ok(remote), Some(nested), Some(object)) => {
                    let below = object.try_into_commit()?.tree_id()?.detach();
                    let beneath = map_submodules(nested)?;
                    Some((remote, list_gitlinks(nested, below, &beneath)?))
                }
                (Ok(_) | Err(_), _, _) => None,
            };
            let inner = children.into_iter().flat_map(|(remote, links)| iter::repeat(remote).zip(links));
            pending.extend(inner.map(|(remote, (within, located, checkout, held))| {
                let joined = BString::from([path.as_slice(), b"/", within.as_slice()].concat());
                (joined, located, checkout, held, Some(remote.clone()), parents.clone())
            }));
            (path, reached)
        };
        Some(link)
    });
    let (refused, remotes) = links.try_fold((Vec::new(), BTreeMap::<BString, Vec<BString>>::new()), |(mut refused, mut remotes), link| {
        let (path, reached) = link?;
        match reached {
            Ok(remote) => remotes.entry(remote.to_bstring()).or_default().push(path),
            Err(reason) => refused.push((path, reason)),
        }
        Ok::<_, ImageError>((refused, remotes))
    })?;
    Ok((submodules, refused, remotes))
}

#[expect(clippy::expect_used, reason = "A path the system names holds no NUL")]
async fn ask_remote(remote: &BStr) -> Result<bool, ImageError> {
    let asking = tempfile::tempdir()?;
    let asked = asking.path().join("asked");
    let mut helper = OsString::from("credential.helper=!f() { : > ");
    helper.push(OsStr::from_bytes(&shlex::bytes::try_quote(asked.as_os_str().as_encoded_bytes()).expect("a temporary path holds no NUL")));
    helper.push("; echo quit=1; }; f");
    let mut command = Command::new("git");
    command.args(["-c", "credential.helper=", "-c"]).arg(helper).arg("ls-remote").arg(OsStr::from_bytes(remote)).arg("HEAD").current_dir(&asking);
    command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").env_remove("GIT_ASKPASS");
    let (line, output) = run(&mut command).await?;
    match (output.status.success(), fs_err::tokio::try_exists(&asked).await?) {
        (true, _) => Ok(true),
        (false, true) => Ok(false),
        (false, false) => Err(ImageError::from_status(line, output.status, &output.stderr)),
    }
}

fn name_snapshot(repo: &mut Repository, tree: ObjectId, head: ObjectId, revision: Option<ObjectId>, working: Option<ObjectId>) -> Result<ObjectId, ImageError> {
    let name = format!("{SNAPSHOTS}{tree}");
    let previous = repo.try_find_reference(&name)?.map(|mut reference| reference.peel_to_commit()).transpose()?;
    let standing = previous.filter(|commit| commit.parent_ids().map(gix::Id::detach).eq(revision)).map(|commit| commit.id);
    let commit = match (revision, standing.or(working)) {
        (Some(revision), _) if tree == head => revision,
        (_, Some(commit)) => commit,
        (_, None) => {
            let committer = repo.committer_or_set_generic_fallback()?.to_owned()?;
            let author = repo.author().transpose()?.map(|author| author.to_owned()).transpose()?.unwrap_or_else(|| committer.clone());
            let (mut one, mut other) = (TimeBuf::default(), TimeBuf::default());
            repo.new_commit_as(committer.to_ref(&mut one), author.to_ref(&mut other), "zirbana snapshot", tree, revision)?.id
        }
    };
    repo.reference(build_ref(commit).as_str(), commit, PreviousValue::Any, "zirbana snapshot")?;
    repo.reference(name.as_str(), commit, PreviousValue::Any, "zirbana snapshot")?;
    Ok(commit)
}

pub async fn read_entries(folder: PathBuf, kind: fn(&FileType) -> bool, judged: fn(&Path) -> Result<Option<bool>, ImageError>) -> Result<BTreeMap<String, Entry>, ImageError> {
    task::spawn_blocking(move || {
        let listed = match fs_err::read_dir(&folder) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            listed => listed?,
        };
        listed
            .filter_map(|read| {
                let entry: Result<_, ImageError> = (|| {
                    let entry = read?;
                    let chosen = kind(&entry.file_type()?);
                    let path = entry.path();
                    match path.file_name().and_then(OsStr::to_str).filter(|_| chosen) {
                        Some(key) => Ok(Some((key.to_owned(), Entry::read(&path, judged(&path)?)?))),
                        None => Ok(None),
                    }
                })();
                match entry {
                    Err(ImageError::Io(absent)) if absent.kind() == io::ErrorKind::NotFound => None,
                    other => other.transpose(),
                }
            })
            .collect()
    })
    .await
    .map_err(io::Error::from)?
}

pub async fn read_snapshots(cache: &Path) -> Result<BTreeMap<String, Entry>, ImageError> {
    let walked = |repository: &Path| -> Result<Option<bool>, ImageError> {
        let config = repository.join("config");
        let bytes = match fs_err::read(&config) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        let file = gix::config::File::from_bytes_no_includes(
            &bytes,
            gix::config::file::Metadata::from(gix::config::Source::Local),
            gix::config::file::init::Options::default(),
        )?;
        match file.string(Core::WORKTREE) {
            Some(worktree) => Ok(Some(fs_err::exists(gix::path::from_bstring(worktree)?)?)),
            None => Ok(None),
        }
    };
    read_entries(cache.to_owned(), FileType::is_dir, walked).await
}

pub async fn remove_snapshots(cache: &Path, keys: BTreeSet<String>, bound: NonZero<usize>) -> Result<(), NEVec<ImageError>> {
    let removals = stream::iter(keys).map(async |key| match fs_err::tokio::remove_dir_all(cache.join(key)).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed.map_err(ImageError::from),
    });
    let failed = removals.buffer_unordered(bound.get()).filter_map(async |removed| removed.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

async fn run(command: &mut Command) -> Result<(String, Output), ImageError> {
    let line = format!("{:?}", command.as_std());
    match command.stdin(Stdio::null()).kill_on_drop(true).output().await {
        Ok(output) => Ok((line, output)),
        Err(source) => Err(ImageError::Unrun { command: line, source }),
    }
}
