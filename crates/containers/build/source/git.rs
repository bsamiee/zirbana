use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::entry::{Kind, Status};
use gix::index::State;
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::tree::EntryKind;
use gix::objs::tree::Editor;
use gix::progress::Discard;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::submodule::config::Ignore;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};
use itertools::Itertools;
use oci_spec::image::Sha256Digest;
use tempfile::TempDir;
use zirbana_filesystem::existing;

use crate::source::{Captured, Refusal, SourceError, bare, entries, located, named};

// --- [TYPES] ---------------------------------------------------------------------------

enum OnDisk {
    Absent,
    File { recorded: Option<Mode> },
    Repository,
}

struct Link {
    path: BString,
    pinned: Option<ObjectId>,
}

struct Nested {
    path: BString,
    tree: ObjectId,
    objects: PathBuf,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

pub(super) fn capture(folder: &Path) -> Result<Captured, SourceError> {
    let found = match gix::discover(folder) {
        Err(error) if error.is_not_found() => None,
        discovered => Some(discovered?),
    };
    let root = found.as_ref().and_then(Repository::workdir).map(fs_err::canonicalize).transpose()?;
    let tracked = found.filter(|_| root.is_some_and(|root| folder.starts_with(root)));
    let (storage, staged) = bare(tracked.as_ref().map_or_default(Repository::object_hash))?;
    let repository = match tracked {
        Some(repository) => repository,
        None => {
            let mut untracked = staged.to_thread_local();
            untracked.set_workdir(folder.to_path_buf())?;
            untracked
        }
    };
    let index = repository.index_or_empty()?;
    write(storage, repository, &index.into(), folder, Vec::new())
}

pub(super) fn write(storage: TempDir, mut repository: Repository, index: &IndexPersistedOrInMemory, folder: &Path, conflicted: Vec<(BString, Refusal)>) -> Result<Captured, SourceError> {
    let root = repository.workdir().map(fs_err::canonicalize).transpose()?;
    let prefix = root.and_then(|root| folder.strip_prefix(root).ok().map(Path::to_path_buf)).unwrap_or_default();
    let mut config = repository.config_snapshot_mut();
    core::iter::from_fn(|| config.remove_section("filter", "lfs")).for_each(drop);
    config.commit()?;

    let own = Some(repository.common_dir().to_path_buf()).filter(|held| held != storage.path()).map(|held| held.join("objects"));
    borrow(&mut repository, storage.path(), own.iter())?;
    let (working, links) = working_tree(&repository, index, &prefix)?;
    let (nested, dirty) = nested(&repository, links)?;
    borrow(&mut repository, storage.path(), own.iter().chain(nested.iter().map(|inner| &inner.objects)))?;
    let whole = edited(&repository, working, nested.into_iter().map(|inner| (inner.path, EntryKind::Tree, inner.tree)))?;
    let (whole, pointers) = with_large_files(&repository, whole, &prefix)?;

    let unmerged = index.entries().iter().filter(|entry| entry.stage() != Stage::Unconflicted).map(|entry| (entry.path(index).to_owned(), Refusal::Unmerged)).dedup();
    let refused = conflicted.into_iter().chain(unmerged).chain(dirty).chain(pointers);
    let refused = refused.filter_map(|(path, reason)| Some((named(located(&path).strip_prefix(&prefix).ok()?), reason))).collect();
    let tree = if prefix.as_os_str().is_empty() {
        whole
    } else {
        let held = repository.find_tree(whole)?.lookup_entry_by_path(&prefix)?.filter(|entry| entry.mode().is_tree());
        held.map_or_else(|| ObjectId::empty_tree(repository.object_hash()), |entry| entry.object_id())
    };
    Ok(Captured { storage, tree, refused })
}

fn borrow<'held>(repository: &mut Repository, storage: &Path, stores: impl IntoIterator<Item = &'held PathBuf>) -> Result<(), SourceError> {
    let alternates = stores.into_iter().map(|objects| {
        let objects = fs_err::canonicalize(objects)?;
        Ok([gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr()).as_bytes(), b"\n"].concat())
    });
    fs_err::write(storage.join("objects/info/alternates"), alternates.collect::<io::Result<Vec<_>>>()?.concat())?;
    repository.objects = gix::open(storage)?.objects;
    Ok(())
}

fn edited(repository: &Repository, tree: ObjectId, entries: impl IntoIterator<Item = (BString, EntryKind, ObjectId)>) -> Result<ObjectId, SourceError> {
    let root = repository.find_tree(tree)?;
    let mut editor = Editor::new(root.decode()?.into(), &repository.objects, repository.object_hash());
    for (path, kind, object) in entries {
        editor.upsert(path.split_str("/").filter(|part| !part.is_empty()), kind, object)?;
    }
    Ok(editor.write(|written| repository.write_object(written).map(gix::Id::detach))?)
}

// --- [WORKING_TREE]

fn working_tree(repository: &Repository, index: &IndexPersistedOrInMemory, prefix: &Path) -> Result<(ObjectId, Vec<Link>), SourceError> {
    let changes = changes(repository, index, prefix)?;
    let capabilities = repository.filesystem_options()?;
    let folders = capabilities.ignore_case.then(|| index.prepare_icase_backing());
    let spelled = |path: &BString| {
        let recorded = folders.as_ref().and_then(|folders| {
            path.rfind_iter("/").find_map(|end| {
                let (folder, rest) = path.split_at(end);
                let held = index.entry_closest_to_directory_or_directory_icase(folder.as_bstr(), true, folders)?;
                Some(BString::from([held.path(index).get(..end)?, rest].concat()))
            })
        });
        recorded.unwrap_or_else(|| path.clone())
    };
    let kind_of = |kind, recorded| match (kind, recorded) {
        (EntryKind::Blob, Some(Mode::SYMLINK)) if !capabilities.symlink => EntryKind::Link,
        (EntryKind::Blob | EntryKind::BlobExecutable, Some(Mode::FILE_EXECUTABLE)) if !capabilities.executable_bit => EntryKind::BlobExecutable,
        (EntryKind::BlobExecutable, _) if !capabilities.executable_bit => EntryKind::Blob,
        (kind, _) => kind,
    };

    let attributes = repository.attributes_only(index, Source::WorktreeThenIdMapping)?.detach();
    let mut pipeline = gix::filter::Pipeline::new(repository, attributes)?;
    let files = changes.iter().filter_map(|(path, disk)| match disk {
        OnDisk::File { recorded } => {
            let object = pipeline.worktree_file_to_object(path.as_bstr(), index);
            object.map(|object| object.map(|(id, kind, _)| (spelled(path), kind_of(kind, *recorded), id))).transpose()
        }
        OnDisk::Absent | OnDisk::Repository => None,
    });
    let files = files.collect::<Result<Vec<_>, gix::Error>>()?;

    let ignored = repository.submodules()?.into_iter().flatten().filter_map(|module| match module.ignore() {
        Ok(Some(Ignore::All)) => module.try_path().transpose(),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    });
    let ignored = ignored.collect::<Result<BTreeSet<_>, gix::Error>>()?;
    let staged = index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
    let kept = staged.map(|entry| (entry.path(index).to_owned(), entry)).filter(|(path, _)| !changes.contains_key(path)).collect::<Vec<_>>();
    let recorded = kept.iter().filter(|(path, entry)| entry.mode.is_submodule() && located(path).starts_with(prefix));
    let recorded = recorded.map(|(path, entry)| Link { path: path.clone(), pinned: ignored.contains(path).then_some(entry.id) });
    let added = changes.iter().filter(|(_, disk)| matches!(disk, OnDisk::Repository)).map(|(path, _)| Link { path: spelled(path), pinned: None });
    let links = recorded.chain(added).collect();
    let entries = kept.into_iter().filter_map(|(path, entry)| Some((path, entry.mode.to_tree_entry_mode()?.kind(), entry.id)));
    Ok((edited(repository, ObjectId::empty_tree(repository.object_hash()), entries.chain(files))?, links))
}

fn changes(repository: &Repository, index: &IndexPersistedOrInMemory, prefix: &Path) -> Result<BTreeMap<BString, OnDisk>, SourceError> {
    let patterns = (!prefix.as_os_str().is_empty()).then(|| BString::from([b":(top,literal)".as_slice(), prefix.as_os_str().as_bytes()].concat()));
    let status =
        repository.status(Discard)?.index(index.clone()).untracked_files(UntrackedFiles::Files).index_worktree_submodules(None).index_worktree_rewrites(None).into_index_worktree_iter(patterns)?;
    Ok(status.filter_map(|item| item.map(change).transpose()).collect::<Result<_, gix::Error>>()?)
}

fn change(item: Item) -> Option<(BString, OnDisk)> {
    match item {
        Item::Modification { rela_path, status: EntryStatus::Change(Change::Removed), .. } => Some((rela_path, OnDisk::Absent)),
        Item::Modification { entry, rela_path, status: EntryStatus::Change(Change::Type { .. } | Change::Modification { .. }) | EntryStatus::IntentToAdd, .. } =>
            Some((rela_path, OnDisk::File { recorded: Some(entry.mode) })),
        Item::DirectoryContents { entry, .. } if entry.status == Status::Untracked =>
            Some((entry.rela_path, if entry.disk_kind == Some(Kind::Repository) { OnDisk::Repository } else { OnDisk::File { recorded: None } })),
        Item::Modification { .. } | Item::DirectoryContents { .. } | Item::Rewrite { .. } => None,
    }
}

// --- [NESTED_REPOSITORIES]

fn nested(repository: &Repository, mut pending: Vec<Link>) -> Result<(Vec<Nested>, Vec<(BString, Refusal)>), SourceError> {
    let (mut found, mut refused) = (Vec::new(), Vec::new());
    while let Some(Link { path, pinned }) = pending.pop() {
        let checkout = repository.workdir_path(&path).unwrap_or_default();
        if !fs_err::exists(checkout.join(".git"))? {
            continue;
        }
        let inner = gix::open(checkout)?;
        let head = inner.head()?.try_peel_to_id()?.map(gix::Id::detach);
        let is_changed = inner.status(Discard)?.untracked_files(UntrackedFiles::Collapsed).into_iter(None)?.next().transpose()?.is_some();
        if is_changed || head.is_none() {
            refused.push((path.clone(), Refusal::DirtySubmodule));
        }
        if let Some(commit) = pinned.or(head).map(|commit| inner.try_find_object(commit)).transpose()?.flatten() {
            let tree = commit.peel_to_tree()?.id;
            let links = entries(&inner, tree)?.into_iter().filter(|entry| entry.mode.is_commit());
            pending.extend(links.map(|entry| Link { path: BString::from([path.as_slice(), b"/", entry.filepath.as_slice()].concat()), pinned: None }));
            found.push(Nested { path, tree, objects: inner.common_dir().join("objects") });
        }
    }
    Ok((found, refused))
}

// --- [LARGE_FILES]

fn with_large_files(repository: &Repository, tree: ObjectId, prefix: &Path) -> Result<(ObjectId, Vec<(BString, Refusal)>), SourceError> {
    let index = repository.index_from_tree(&tree)?;
    let (mut fetched, mut refused) = (Vec::new(), Vec::new());
    for (path, mode, object) in large_files(repository, &index)?.into_iter().filter(|(path, ..)| located(path).starts_with(prefix)) {
        if repository.try_find_object(object)?.is_some_and(|held| is_pointer(&held.data)) {
            let bytes = repository.workdir_path(&path).map(|file| existing(fs_err::read(file))).transpose()?.flatten();
            match (bytes.filter(|bytes| !is_pointer(bytes)), mode.to_tree_entry_mode()) {
                (Some(bytes), Some(recorded)) => fetched.push((path, recorded.kind(), repository.write_blob(bytes)?.detach())),
                (None, _) | (_, None) => refused.push((path, Refusal::LfsPointer)),
            }
        }
    }
    Ok((edited(repository, tree, fetched)?, refused))
}

fn large_files(repository: &Repository, index: &State) -> Result<Vec<(BString, Mode, ObjectId)>, gix::Error> {
    let mut attributes = repository.attributes_only(index, Source::WorktreeThenIdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut is_large = |path: &BStr| {
        let is_lfs = |matched: gix::attrs::search::Match<'_>| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into());
        Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(is_lfs))
    };
    let files = index.entries().iter().filter(|entry| matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE));
    files.filter_map(|entry| is_large(entry.path(index)).map(|large| large.then(|| (entry.path(index).to_owned(), entry.mode, entry.id))).transpose()).collect()
}

fn is_pointer(bytes: &[u8]) -> bool {
    const POINTER_LIMIT: usize = 1024;
    str::from_utf8(bytes).ok().filter(|text| text.len() < POINTER_LIMIT && text.ends_with('\n')).is_some_and(|text| {
        let mut lines = text.lines();
        matches!(lines.next(), Some("version https://git-lfs.github.com/spec/v1" | "version https://hawser.github.com/spec/v1"))
            && lines.clone().filter_map(|line| line.strip_prefix("oid sha256:")).any(|value| value.parse::<Sha256Digest>().is_ok())
            && lines.filter_map(|line| line.strip_prefix("size ")).any(|value| value.parse::<u64>().is_ok())
    })
}
