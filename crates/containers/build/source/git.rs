use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Write};
use std::{os::unix::ffi::OsStrExt, panic, path::Path, sync::Arc, thread};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::tree::EntryKind;
use gix::objs::Tree;
use gix::objs::tree::Entry;
use gix::progress::Discard;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::plumbing::index_as_worktree_with_renames::Summary;
use gix::status::{Submodule, UntrackedFiles};
use gix::submodule::config::Ignore;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use gix::{dir::entry::Kind, index::State};
use itertools::Itertools;
use tempfile::TempDir;
use tokio::sync::OnceCell;
use zirbana_filesystem::existing;

use crate::source::{Descendant, Refusal, Snapshot, SourceError, Unavailable, WorkingTree, bare, entries, options, path_bytes, path_from_bytes};

// --- [VALUES] --------------------------------------------------------------------------

const LFS_POINTER_LIMIT: u64 = 1024;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Checkout {
    pub(super) repository: Repository,
    pub(super) storage: TempDir,
    pub(super) index: IndexPersistedOrInMemory,
    pub(super) tree: ObjectId,
    pub(super) conflicts: Vec<(BString, Refusal)>,
}

impl Checkout {
    pub(super) fn capture(self, folder: &Path, archived: Vec<(Vec<u8>, Unavailable)>) -> Result<WorkingTree, SourceError> {
        let Self { mut repository, storage, index, tree: staged_tree, mut conflicts } = self;
        let root = repository.workdir().map(fs_err::canonicalize).transpose()?.unwrap_or_default();
        let prefix = folder.strip_prefix(&root).unwrap_or_else(|_| Path::new(""));
        let mut config = repository.config_snapshot_mut();
        core::iter::from_fn(|| config.remove_section("filter", "lfs")).for_each(drop);
        config.commit()?;

        let (removed, changed) = changes(&repository, &index, &root, prefix, &mut conflicts)?.into_iter().partition::<Vec<_>, _>(|item| matches!(item.summary(), Some(Summary::Removed)));
        let removed = removed.iter().map(Item::rela_path).collect::<BTreeSet<_>>();
        let mut index = index.into_owned();
        index.remove_entries(|_, path, _| removed.contains(path));

        let (submodules, dirty) = submodule_entries(&repository, &storage, &index, &changed, prefix)?;
        let git = ThreadSafeRepository::open_opts(storage.path(), options())?;
        repository.objects = git.to_thread_local().objects;
        let (changed, unreadable): (Vec<_>, Vec<_>) = worktree_entries(&repository, &index, &changed)?.into_iter().partition_result();
        let whole = edit_tree(&repository, staged_tree, removed, changed.into_iter().chain(submodules))?;
        let own = match repository.find_tree(whole)?.lookup_entry_by_path(prefix)? {
            _ if prefix.as_os_str().is_empty() => whole,
            Some(entry) if entry.mode().is_tree() => entry.object_id(),
            _ => repository.write_object(Tree::empty())?.detach(),
        };
        let files = repository.index_from_tree(&own)?;
        let (fetched, pointers): (Vec<_>, Vec<_>) = resolve_lfs(&repository, &index, &files, prefix)?.into_iter().partition_result();
        let unread = files.entries().iter().filter_map(|entry| {
            let reason = match entry.mode {
                mode if mode.is_submodule() => Refusal::Uninitialized,
                _ if !repository.has_object(entry.id) => Refusal::Unfetched,
                _ => return None,
            };
            Some((entry.path(&files).to_owned(), reason))
        });
        let inherited = archived.into_iter().map(|(path, failure)| (BString::from(path), failure));
        let problems = conflicts.into_iter().chain(unreadable).map(|(path, reason)| (path, reason.into()));
        let within = problems.chain(dirty).chain(inherited).filter_map(|(path, failure)| Some((path_bytes(path_from_bytes(&path).strip_prefix(prefix).ok()?), failure)));
        let refusals = unread.chain(pointers).map(|(path, reason)| (path, reason.into())).chain(within).collect::<BTreeMap<_, _>>();
        let tree = (!fetched.is_empty()).then(|| edit_tree(&repository, own, [], fetched)).transpose()?.unwrap_or(own);
        let tree = readable_tree(&repository, tree, &refusals)?;
        let files = (tree != own).then(|| repository.index_from_tree(&tree)).transpose()?.unwrap_or(files);
        let source = Snapshot { tree, git, storage: Arc::new(storage) };
        Ok(WorkingTree { source, files: Arc::new(files), refusals: Arc::new(refusals), manifests: OnceCell::new() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPOSITORY]

pub(super) fn checkout(folder: &Path) -> Result<Checkout, SourceError> {
    let found = match gix::discover(folder) {
        Err(error) if error.is_not_found() => None,
        discovered => Some(discovered?).filter(|repository| repository.workdir().is_some()),
    };
    let (repository, storage) = match found {
        Some(repository) => overlay(repository)?,
        None => {
            let (storage, git) = bare(gix::hash::Kind::default())?;
            let mut untracked = git.to_thread_local();
            untracked.set_workdir(folder.to_path_buf())?;
            (untracked, storage)
        }
    };
    let index = IndexPersistedOrInMemory::from(repository.index_or_empty()?);
    let unmerged = index.entries().iter().filter(|entry| entry.stage() != Stage::Unconflicted).map(|entry| (entry.path(&index).to_owned(), Refusal::Unmerged));
    let conflicts = unmerged.dedup().collect();
    let tree = index_tree(&repository, &index)?;
    Ok(Checkout { repository, storage, index, tree, conflicts })
}

pub(super) fn overlay(mut repository: Repository) -> Result<(Repository, TempDir), SourceError> {
    let (storage, _) = bare(repository.object_hash())?;
    add_alternate(&storage, &repository)?;
    repository.objects = gix::open_opts(storage.path(), options())?.objects;
    Ok((repository, storage))
}

fn add_alternate(storage: &TempDir, held: &Repository) -> Result<(), SourceError> {
    let objects = fs_err::canonicalize(held.common_dir().join("objects"))?;
    let mut alternates = fs_err::OpenOptions::new().create(true).append(true).open(storage.path().join("objects/info/alternates"))?;
    Ok(alternates.write_all(&[gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr()).as_bytes(), b"\n"].concat())?)
}

fn map_chunks<'held, T: Sync, R: Send>(repository: &Repository, items: &'held [T], work: impl Fn(&Repository, &'held [T]) -> Result<Vec<R>, SourceError> + Sync) -> Result<Vec<R>, SourceError> {
    const MIN_CHUNK_SIZE: usize = 500;
    let (shared, chunk_size) = (repository.clone().into_sync(), items.len().div_ceil(gix::parallel::num_threads(None)).max(MIN_CHUNK_SIZE));
    thread::scope(|scope| {
        let running = items.chunks(chunk_size).map(|own| scope.spawn(|| work(&shared.to_thread_local(), own))).collect::<Vec<_>>();
        running.into_iter().map(|running| running.join().unwrap_or_else(|panicked| panic::resume_unwind(panicked))).flatten_ok().collect()
    })
}

// --- [TREES]

fn changes(repository: &Repository, index: &IndexPersistedOrInMemory, root: &Path, prefix: &Path, refused: &mut Vec<(BString, Refusal)>) -> Result<Vec<Item>, SourceError> {
    let patterns = (!prefix.as_os_str().is_empty()).then(|| BString::from([b":(top,literal)".as_slice(), prefix.as_os_str().as_bytes()].concat()));
    let status = repository.status(Discard)?.index(index.clone()).untracked_files(UntrackedFiles::Files).index_worktree_submodules(None).index_worktree_rewrites(None);
    let error = match status.into_index_worktree_iter(patterns)?.collect::<Result<_, _>>() {
        Err(error) if error.is_permission_denied() => error,
        result => return Ok(result?),
    };
    let folder = root.join(prefix);
    let listing =
        fs_err::symlink_metadata(&folder).is_ok_and(|entry| entry.is_dir()).then(|| fs_err::read_dir(&folder)?.map(|entry| entry.map(|item| item.file_name())).collect::<Result<BTreeSet<_>, _>>());
    let Some(Ok(mut children)) = listing else {
        if prefix.as_os_str().is_empty() {
            return Err(error.into());
        }
        refused.push((path_bytes(prefix), Refusal::Unreadable));
        return Ok(Vec::new());
    };
    let tracked = index.prefixed_entries(prefix.as_os_str().as_bytes().as_bstr()).unwrap_or_default();
    let names = tracked.iter().filter_map(|entry| path_from_bytes(entry.path(index)).strip_prefix(prefix).ok()?.iter().next());
    children.extend(names.dedup().map(ToOwned::to_owned));
    children.remove(std::ffi::OsStr::new(".git"));
    children.into_iter().map(|name| changes(repository, index, root, &prefix.join(name), refused)).flatten_ok().collect()
}

fn index_tree(repository: &Repository, index: &State) -> Result<ObjectId, SourceError> {
    if let Some(recorded) = index.tree().filter(|recorded| recorded.num_entries.is_some()) {
        return Ok(recorded.id);
    }
    let staged = index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
    let staged = staged.filter_map(|entry| Some(Entry { mode: entry.mode.to_tree_entry_mode()?, filename: entry.path(index).trim_end_with(|end| end == '/').into(), oid: entry.id }));
    edit_tree(repository, ObjectId::empty_tree(repository.object_hash()), [], staged)
}

fn edit_tree<'held>(repository: &Repository, tree: ObjectId, removed: impl IntoIterator<Item = &'held BStr>, placed: impl IntoIterator<Item = Entry>) -> Result<ObjectId, SourceError> {
    let mut editor = repository.edit_tree(tree)?.detach();
    removed.into_iter().try_for_each(|path| editor.remove(path.split_str("/")).map(drop))?;
    placed.into_iter().try_for_each(|Entry { mode, filename, oid }| editor.upsert(filename.split_str("/"), mode.kind(), oid).map(drop))?;
    Ok(editor.write(|written| repository.write_object(written).map(gix::Id::detach))?)
}

pub(super) fn readable_tree(repository: &Repository, tree: ObjectId, refusals: &BTreeMap<BString, Unavailable>) -> Result<ObjectId, SourceError> {
    match refusals.first_key_value() {
        None => Ok(tree),
        Some((root, _)) if root.is_empty() => Ok(ObjectId::empty_tree(repository.object_hash())),
        Some(_) => edit_tree(repository, tree, refusals.keys().map(|path| path.as_bstr()), []),
    }
}

fn worktree_entries(repository: &Repository, index: &State, changed: &[Item]) -> Result<Vec<Result<Entry, (BString, Refusal)>>, SourceError> {
    let capabilities = repository.filesystem_options()?;
    let folders = capabilities.ignore_case.then(|| index.prepare_icase_backing());
    let spelled = |path: &BStr| {
        path.rfind_iter("/").find_map(|end| {
            let held = index.entry_closest_to_directory_or_directory_icase(path.get(..end)?.as_bstr(), true, folders.as_ref()?)?;
            Some(BString::from([held.path(index).get(..end)?, path.get(end..)?].concat()))
        })
    };
    map_chunks(repository, changed, |repository, changed| {
        let mut pipeline = gix::filter::Pipeline::new(repository, repository.attributes_only(index, Source::WorktreeThenIdMapping)?.detach())?;
        let placed = changed.iter().filter(|item| !matches!(item.summary(), None | Some(Summary::Conflict))).filter_map(|item| {
            let (path, recorded) = match item {
                Item::DirectoryContents { entry, .. } if entry.disk_kind == Some(Kind::Repository) => return None,
                Item::Modification { entry, rela_path, .. } => (rela_path.clone(), Some(entry.mode)),
                untracked => (spelled(untracked.rela_path()).unwrap_or_else(|| untracked.rela_path().to_owned()), None),
            };
            Some(match pipeline.worktree_file_to_object(item.rela_path(), index).transpose()? {
                Ok((oid, kind, _)) => {
                    let kind = match (kind, recorded) {
                        (EntryKind::Blob, Some(Mode::SYMLINK)) if !capabilities.symlink => EntryKind::Link,
                        (EntryKind::Blob, Some(Mode::FILE_EXECUTABLE)) if !capabilities.executable_bit => EntryKind::BlobExecutable,
                        (EntryKind::BlobExecutable, recorded) if !capabilities.executable_bit && recorded != Some(Mode::FILE_EXECUTABLE) => EntryKind::Blob,
                        (kind, _) => kind,
                    };
                    Ok(Entry { mode: kind.into(), filename: path, oid })
                }
                Err(error) => {
                    tracing::warn!(%path, %error, "could not read a source file");
                    Err((path, Refusal::Unreadable))
                }
            })
        });
        Ok(placed.collect())
    })
}

// --- [SUBMODULES]

fn submodule_entries(repository: &Repository, storage: &TempDir, index: &State, changed: &[Item], prefix: &Path) -> Result<(Vec<Entry>, BTreeMap<BString, Unavailable>), SourceError> {
    let modules = repository.submodules()?.into_iter().flatten().collect::<Vec<_>>();
    let is_kept = |path: &BStr| modules.iter().any(|module| matches!(module.ignore(), Ok(Some(Ignore::All))) && module.path().is_ok_and(|held| held == path));
    let recorded = index.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| (entry.path(index).to_owned(), is_kept(entry.path(index)).then_some(entry.id)));
    let added = changed.iter().filter_map(|item| match item {
        Item::DirectoryContents { entry, .. } if entry.disk_kind == Some(Kind::Repository) => Some((entry.rela_path.clone(), None)),
        _ => None,
    });
    let mut pending = recorded.chain(added).filter(|(path, _)| path_from_bytes(path).starts_with(prefix)).collect::<Vec<_>>();
    let (mut placed, mut refused) = (Vec::new(), BTreeMap::<BString, Unavailable>::new());
    let unlisted = |reason, nested: Option<&Path>| {
        let folder = nested.map_or_else(Vec::new, |name| name.as_os_str().as_bytes().to_vec());
        (Err(Unavailable { reason, descendants: BTreeSet::from([Descendant::Unlisted(folder)]) }), Vec::new())
    };
    let read = |path: &BStr, kept: Option<ObjectId>, nested: Option<&Path>| {
        let checkout = repository.workdir_path(path).unwrap_or_default();
        if !fs_err::exists(checkout.join(".git"))? {
            return Ok::<_, SourceError>(unlisted(Refusal::Uninitialized, nested));
        }
        let inner = gix::open(checkout)?.with_object_memory();
        let tree_of = |commit: ObjectId| Ok::<_, SourceError>(inner.find_object(commit)?.peel_to_tree()?.id);
        let head = inner.head()?.try_peel_to_id()?.map(|commit| tree_of(commit.detach())).transpose()?;
        let tree = kept.map(tree_of).transpose()?.or(head).unwrap_or_else(|| ObjectId::empty_tree(inner.object_hash()));
        let indexed = inner.index_or_empty()?;
        let edits = inner.status(Discard)?.untracked_files(UntrackedFiles::Files).index_worktree_submodules(Submodule::Given { ignore: Ignore::Dirty, check_dirty: false });
        let edits = edits
            .index_worktree_rewrites(None)
            .into_index_worktree_iter(None)?
            .map(|item| {
                let item = item?;
                let differs = item.summary().is_some() && !matches_lfs_content(&inner, &indexed, &item)?;
                Ok::<_, SourceError>(differs.then_some(item))
            })
            .flatten_ok()
            .collect::<Result<Vec<_>, _>>()?;
        let files = entries(&inner, tree)?;
        let link = |name: &BStr| BString::from([path.as_bytes(), b"/", name.as_bytes()].concat());
        let links = files.iter().filter(|entry| entry.mode.is_commit()).map(|entry| link(entry.filepath.as_bstr()));
        let dirty = nested.is_some() || !edits.is_empty() || head != Some(index_tree(&inner, &indexed)?);
        if !dirty {
            add_alternate(storage, &inner)?;
            return Ok((Ok(tree), links.collect()));
        }
        let staged = indexed.entries().iter().filter(|entry| !entry.mode.is_sparse()).map(|entry| (entry.path(&indexed), entry.mode.is_submodule()));
        let untracked = edits.iter().filter_map(|item| match item {
            Item::DirectoryContents { entry, .. } => Some((entry.rela_path.as_bstr(), entry.disk_kind == Some(Kind::Repository))),
            _ => None,
        });
        let names = staged.chain(untracked);
        let links = links.chain(names.clone().filter(|(_, module)| *module).map(|(name, _)| link(name))).sorted_unstable().dedup().collect();
        let committed = files.iter().filter(|entry| entry.mode.is_blob_or_symlink()).map(|entry| entry.filepath.as_bstr());
        let descendants = committed
            .chain(names.filter(|(_, module)| !*module).map(|(name, _)| name))
            .sorted_unstable()
            .dedup()
            .map(|name| Descendant::File(nested.map_or_else(|| name.to_vec(), |root| root.join(path_from_bytes(name)).into_os_string().into_encoded_bytes())))
            .collect();
        Ok((Err(Unavailable { reason: Refusal::DirtySubmodule, descendants }), links))
    };
    while let Some((path, kept)) = pending.pop() {
        let folder = path_from_bytes(&path);
        let ancestor = folder.ancestors().skip(1).find(|at| refused.contains_key(at.as_os_str().as_bytes()));
        let nested = ancestor.and_then(|root| folder.strip_prefix(root).ok());
        let (source, links) = read(path.as_bstr(), kept, nested).unwrap_or_else(|error| {
            tracing::warn!(%path, %error, "could not read submodule");
            unlisted(Refusal::Unreadable, nested)
        });
        pending.extend(links.into_iter().map(|name| (name, None)));
        match (source, ancestor.and_then(|root| refused.get_mut(root.as_os_str().as_bytes()))) {
            (Ok(tree), _) => placed.push(Entry { mode: EntryKind::Tree.into(), filename: path, oid: tree }),
            (Err(failure), Some(root)) => root.descendants.extend(failure.descendants),
            (Err(failure), None) => {
                refused.insert(path, failure);
            }
        }
    }
    Ok((placed, refused))
}

// --- [GIT_LFS]

fn lfs_pointers<'repo>(repository: &'repo Repository, index: &State) -> Result<impl FnMut(&Path, ObjectId) -> Result<Option<gix::Object<'repo>>, SourceError> + use<'repo>, SourceError> {
    let mut attributes = repository.attributes_only(index, Source::WorktreeThenIdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    Ok(move |path: &Path, id: ObjectId| {
        let marked = attributes.at_path(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(|matched| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into()));
        let candidate = marked && repository.try_find_header(id)?.is_some_and(|header| header.size() < LFS_POINTER_LIMIT);
        Ok(candidate.then(|| repository.find_object(id)).transpose()?.filter(|object| is_lfs_pointer(&object.data)))
    })
}

fn matches_lfs_content(repository: &Repository, index: &State, item: &Item) -> Result<bool, SourceError> {
    let (entry, path) = match item {
        Item::Modification { entry, rela_path, status: EntryStatus::Change(Change::Modification { executable_bit_changed: false, .. }), .. }
            if matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE) =>
            (entry, rela_path),
        _ => return Ok(false),
    };
    let pointer = lfs_pointers(repository, index)?(path_from_bytes(path), entry.id)?;
    let expected = pointer.as_ref().and_then(|held| held.data.lines().find_map(|line| line.strip_prefix(b"oid sha256:"))).and_then(|oid| ObjectId::from_hex(oid).ok());
    let matching = match (expected, repository.workdir_path(path)) {
        (Some(oid), Some(path)) => existing(fs_err::File::open(path))?.map(|file| zirbana_filesystem::digest(file).map(|digest| oid.as_bytes() == digest.as_slice())).transpose()?.unwrap_or(false),
        _ => false,
    };
    Ok(matching)
}

fn resolve_lfs(repository: &Repository, index: &State, files: &State, prefix: &Path) -> Result<Vec<Result<Entry, (BString, Refusal)>>, SourceError> {
    map_chunks(repository, files.entries(), |repository, entries| {
        let mut pointer = lfs_pointers(repository, index)?;
        let mut resolve = |path: &Path, id| -> Result<Option<Result<ObjectId, Refusal>>, SourceError> {
            let Some(_) = pointer(path, id)? else { return Ok(None) };
            let file = repository.workdir().map(|root| existing(fs_err::File::open(root.join(path)))).transpose()?.flatten();
            let Some(file) = file else { return Ok(Some(Err(Refusal::LfsPointer))) };
            let size = file.metadata()?.len();
            let mut input = BufReader::new(file);
            let available = size >= LFS_POINTER_LIMIT || !is_lfs_pointer(std::io::BufRead::fill_buf(&mut input)?);
            let resolved = available.then(|| gix::objs::Write::write_stream(&repository.objects, gix::objs::Kind::Blob, size, &mut input)).transpose()?;
            Ok(Some(resolved.ok_or(Refusal::LfsPointer)))
        };
        Ok(entries
            .iter()
            .filter(|entry| matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE))
            .filter_map(|entry| {
                let filename = entry.path(files);
                let path = prefix.join(path_from_bytes(filename));
                let mode = entry.mode.to_tree_entry_mode()?;
                let resolved = resolve(&path, entry.id).unwrap_or_else(|error| {
                    tracing::warn!(path = %path.display(), %error, "could not read a large file");
                    Some(Err(Refusal::Unreadable))
                })?;
                Some(resolved.map(|oid| Entry { mode, filename: filename.to_owned(), oid }).map_err(|reason| (filename.to_owned(), reason)))
            })
            .collect())
    })
}

fn is_lfs_pointer(bytes: &[u8]) -> bool { bytes.lines().next() == Some(b"version https://git-lfs.github.com/spec/v1".as_slice()) }
