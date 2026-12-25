use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::{panic, thread};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::entry::Kind;
use gix::index::State;
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::tree::EntryKind;
use gix::objs::Tree;
use gix::objs::tree::Entry;
use gix::progress::Discard;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree_with_renames::Summary;
use gix::submodule::config::Ignore;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use itertools::Itertools;
use tempfile::TempDir;
use tokio::sync::OnceCell;
use zirbana_filesystem::existing;

use crate::source::{Refusal, Snapshot, SourceError, WorkingTree, bare, entries, located, named, options};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Checkout {
    pub(super) repository: Repository,
    pub(super) storage: TempDir,
    pub(super) index: IndexPersistedOrInMemory,
    pub(super) tree: ObjectId,
    pub(super) refused: Vec<(BString, Refusal)>,
}

impl Checkout {
    pub(super) fn capture(self, folder: &Path) -> Result<WorkingTree, SourceError> {
        let Self { mut repository, storage, index, tree: committed, refused } = self;
        let root = repository.workdir().map(fs_err::canonicalize).transpose()?.unwrap_or_default();
        let prefix = folder.strip_prefix(&root).unwrap_or_else(|_| Path::new(""));
        let mut config = repository.config_snapshot_mut();
        core::iter::from_fn(|| config.remove_section("filter", "lfs")).for_each(drop);
        config.commit()?;

        let patterns = (!prefix.as_os_str().is_empty()).then(|| BString::from([b":(top,literal)".as_slice(), prefix.as_os_str().as_bytes()].concat()));
        let status = repository.status(Discard)?.index(index.clone()).untracked_files(UntrackedFiles::Files).index_worktree_submodules(None).index_worktree_rewrites(None);
        let (removed, changed) = status.into_index_worktree_iter(patterns)?.process_results(|items| items.partition::<Vec<_>, _>(|item| matches!(item.summary(), Some(Summary::Removed))))?;
        let removed = removed.iter().map(Item::rela_path).collect::<BTreeSet<_>>();
        let mut index = index.into_owned();
        index.remove_entries(|_, path, _| removed.contains(path));

        let (nested, dirty) = nested(&repository, &storage, &index, &changed)?;
        let git = ThreadSafeRepository::open_opts(storage.path(), options())?;
        repository.objects = git.to_thread_local().objects;
        let whole = edited(&repository, committed, removed, written(&repository, &index, &changed)?.into_iter().chain(nested))?;
        let own = if prefix.as_os_str().is_empty() {
            whole
        } else {
            let held = repository.find_tree(whole)?.lookup_entry_by_path(prefix)?.filter(|entry| entry.mode().is_tree());
            held.map_or_else(|| Ok(repository.write_object(Tree::empty())?.detach()), |entry| Ok::<_, SourceError>(entry.object_id()))?
        };
        let files = repository.index_from_tree(&own)?;
        let (fetched, pointers): (Vec<_>, Vec<_>) = large_files(&repository, &index, &files, prefix)?.into_iter().partition_result();
        let (tree, files) = if fetched.is_empty() {
            (own, files)
        } else {
            let content = edited(&repository, own, [], fetched)?;
            (content, repository.index_from_tree(&content)?)
        };
        let unread = files.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| (entry.path(&files).to_owned(), Refusal::Uninitialized));
        let within = refused.into_iter().chain(dirty).filter_map(|(path, reason)| Some((named(located(&path).strip_prefix(prefix).ok()?), reason)));
        let refusals = within.chain(pointers).chain(unread).collect();
        Ok(WorkingTree { source: Snapshot { tree, git, storage: Arc::new(storage) }, files: Arc::new(files), refused: refusals, manifests: OnceCell::new() })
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
        Some(repository) => overlaid(repository)?,
        None => {
            let (storage, git) = bare(gix::hash::Kind::default())?;
            let mut untracked = git.to_thread_local();
            untracked.set_workdir(folder.to_path_buf())?;
            (untracked, storage)
        }
    };
    let index = IndexPersistedOrInMemory::from(repository.index_or_empty()?);
    let unmerged = index.entries().iter().filter(|entry| entry.stage() != Stage::Unconflicted).map(|entry| (entry.path(&index).to_owned(), Refusal::Unmerged));
    let refused = unmerged.dedup().collect();
    let tree = indexed(&repository, &index)?;
    Ok(Checkout { repository, storage, index, tree, refused })
}

pub(super) fn overlaid(mut repository: Repository) -> Result<(Repository, TempDir), SourceError> {
    let (storage, _) = bare(repository.object_hash())?;
    borrow(&storage, &repository)?;
    repository.objects = gix::open_opts(storage.path(), options())?.objects;
    Ok((repository, storage))
}

fn borrow(storage: &TempDir, held: &Repository) -> Result<(), SourceError> {
    let objects = fs_err::canonicalize(held.common_dir().join("objects"))?;
    let mut alternates = fs_err::OpenOptions::new().create(true).append(true).open(storage.path().join("objects/info/alternates"))?;
    Ok(alternates.write_all(&[gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr()).as_bytes(), b"\n"].concat())?)
}

fn in_parallel<'held, T: Sync, R: Send>(repository: &Repository, items: &'held [T], work: impl Fn(&Repository, &'held [T]) -> Result<Vec<R>, SourceError> + Sync) -> Result<Vec<R>, SourceError> {
    const LEAST: usize = 500;
    let (shared, share) = (repository.clone().into_sync(), items.len().div_ceil(gix::parallel::num_threads(None)).max(LEAST));
    thread::scope(|scope| {
        let running = items.chunks(share).map(|own| scope.spawn(|| work(&shared.to_thread_local(), own))).collect::<Vec<_>>();
        running.into_iter().map(|running| running.join().unwrap_or_else(|panicked| panic::resume_unwind(panicked))).flatten_ok().collect()
    })
}

// --- [TREES]

fn indexed(repository: &Repository, index: &State) -> Result<ObjectId, SourceError> {
    if let Some(recorded) = index.tree().filter(|recorded| recorded.num_entries.is_some()) {
        return Ok(recorded.id);
    }
    let staged = index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
    let staged = staged.filter_map(|entry| Some(Entry { mode: entry.mode.to_tree_entry_mode()?, filename: entry.path(index).trim_end_with(|end| end == '/').into(), oid: entry.id }));
    edited(repository, ObjectId::empty_tree(repository.object_hash()), [], staged)
}

fn edited<'held>(repository: &Repository, tree: ObjectId, removed: impl IntoIterator<Item = &'held BStr>, placed: impl IntoIterator<Item = Entry>) -> Result<ObjectId, SourceError> {
    let mut editor = repository.edit_tree(tree)?.detach();
    for path in removed {
        editor.remove(path.split_str("/"))?;
    }
    for Entry { mode, filename, oid } in placed {
        editor.upsert(filename.split_str("/"), mode.kind(), oid)?;
    }
    Ok(editor.write(|written| repository.write_object(written).map(gix::Id::detach))?)
}

fn written(repository: &Repository, index: &State, changed: &[Item]) -> Result<Vec<Entry>, SourceError> {
    let capabilities = repository.filesystem_options()?;
    let folders = capabilities.ignore_case.then(|| index.prepare_icase_backing());
    let spelled = |path: &BStr| {
        path.rfind_iter("/").find_map(|end| {
            let held = index.entry_closest_to_directory_or_directory_icase(path.get(..end)?.as_bstr(), true, folders.as_ref()?)?;
            Some(BString::from([held.path(index).get(..end)?, path.get(end..)?].concat()))
        })
    };
    in_parallel(repository, changed, |repository, changed| {
        let mut pipeline = gix::filter::Pipeline::new(repository, repository.attributes_only(index, Source::WorktreeThenIdMapping)?.detach())?;
        let placed = changed.iter().filter(|item| !matches!(item.summary(), None | Some(Summary::Conflict))).filter_map(|item| {
            let (path, recorded) = match item {
                Item::Modification { entry, rela_path, .. } => (rela_path.clone(), Some(entry.mode)),
                untracked => (spelled(untracked.rela_path()).unwrap_or_else(|| untracked.rela_path().to_owned()), None),
            };
            let object = pipeline.worktree_file_to_object(item.rela_path(), index).transpose()?;
            Some(object.map(|(oid, kind, _)| {
                let kind = match (kind, recorded) {
                    (EntryKind::Blob, Some(Mode::SYMLINK)) if !capabilities.symlink => EntryKind::Link,
                    (EntryKind::Blob, Some(Mode::FILE_EXECUTABLE)) if !capabilities.executable_bit => EntryKind::BlobExecutable,
                    (EntryKind::BlobExecutable, recorded) if !capabilities.executable_bit && recorded != Some(Mode::FILE_EXECUTABLE) => EntryKind::Blob,
                    (kind, _) => kind,
                };
                Entry { mode: kind.into(), filename: path, oid }
            }))
        });
        Ok(placed.collect::<Result<_, gix::Error>>()?)
    })
}

// --- [NESTED_REPOSITORIES]

fn nested(repository: &Repository, storage: &TempDir, index: &State, changed: &[Item]) -> Result<(Vec<Entry>, Vec<(BString, Refusal)>), SourceError> {
    let modules = repository.submodules()?.into_iter().flatten().collect::<Vec<_>>();
    let is_kept = |path: &BStr| modules.iter().any(|module| matches!(module.ignore(), Ok(Some(Ignore::All))) && module.path().is_ok_and(|held| held == path));
    let recorded = index.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| (entry.path(index).to_owned(), is_kept(entry.path(index)).then_some(entry.id)));
    let added = changed.iter().filter_map(|item| match item {
        Item::DirectoryContents { entry, .. } if entry.disk_kind == Some(Kind::Repository) => Some((entry.rela_path.clone(), None)),
        _ => None,
    });
    let (mut pending, mut placed, mut refused) = (recorded.chain(added).collect::<Vec<_>>(), Vec::new(), Vec::new());
    while let Some((path, kept)) = pending.pop() {
        let checkout = repository.workdir_path(&path).unwrap_or_default();
        if !fs_err::exists(checkout.join(".git"))? {
            continue;
        }
        let inner = gix::open(checkout)?.with_object_memory();
        let tree_of = |commit: ObjectId| Ok::<_, SourceError>(inner.find_object(commit)?.peel_to_tree()?.id);
        let head = inner.head()?.try_peel_to_id()?.map(|commit| tree_of(commit.detach())).transpose()?;
        let mut edits = inner.status(Discard)?.untracked_files(UntrackedFiles::Collapsed).into_index_worktree_iter(None)?.filter_ok(|item| item.summary().is_some());
        if head != Some(indexed(&inner, &*inner.index_or_empty()?)?) || edits.next().transpose()?.is_some() {
            refused.push((path.clone(), Refusal::DirtySubmodule));
        }
        if let Some(tree) = kept.map(tree_of).transpose()?.or(head) {
            borrow(storage, &inner)?;
            let links = entries(&inner, tree)?.into_iter().filter(|entry| entry.mode.is_commit());
            pending.extend(links.map(|entry| (BString::from([path.as_slice(), b"/", entry.filepath.as_slice()].concat()), None)));
            placed.push(Entry { mode: EntryKind::Tree.into(), filename: path, oid: tree });
        }
    }
    Ok((placed, refused))
}

// --- [LARGE_FILES]

fn large_files(repository: &Repository, index: &State, files: &State, prefix: &Path) -> Result<Vec<Result<Entry, (BString, Refusal)>>, SourceError> {
    in_parallel(repository, files.entries(), |repository, entries| {
        let mut attributes = repository.attributes_only(index, Source::WorktreeThenIdMapping)?;
        let mut filter = attributes.selected_attribute_matches(["filter"]);
        let mut found = Vec::new();
        for entry in entries.iter().filter(|entry| matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)) {
            let path = prefix.join(located(entry.path(files)));
            let is_marked =
                attributes.at_path(&path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(|matched| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into()));
            if is_marked && repository.try_find_object(entry.id)?.is_some_and(|held| is_pointer(&held.data)) {
                let filename = entry.path(files).to_owned();
                let bytes = repository.workdir().map_or(Ok(None), |root| existing(fs_err::read(root.join(path))))?;
                found.push(match bytes.filter(|bytes| !is_pointer(bytes)).zip(entry.mode.to_tree_entry_mode()) {
                    Some((bytes, mode)) => Ok(Entry { mode, filename, oid: repository.write_blob(bytes)?.detach() }),
                    None => Err((filename, Refusal::LfsPointer)),
                });
            }
        }
        Ok(found)
    })
}

fn is_pointer(bytes: &[u8]) -> bool { bytes.len() < 1024 && bytes.starts_with(b"version https://git-lfs.github.com/spec/v1\n") }
