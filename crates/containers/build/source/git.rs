use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::config::tree::Core;
use gix::diff::index::Action;
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::tree::EntryKind;
use gix::progress::Discard;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::submodule::Status;
use gix::submodule::config::Ignore;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};
use oci_spec::image::Sha256Digest;
use tempfile::TempDir;

use crate::source::{Captured, Refusal, SourceError, bare, submodules};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPOSITORY]

pub(super) fn discover(folder: &Path, kept: &Path) -> Result<Repository, SourceError> {
    let found = match gix::discover(folder) {
        Err(error) if error.is_not_found() => None,
        discovered => Some(discovered?),
    };
    let root = found.as_ref().and_then(Repository::workdir).map(fs_err::canonicalize).transpose()?;
    match (found, root) {
        (Some(repository), Some(root)) if folder.starts_with(&root) => Ok(repository),
        _ => open_kept(folder, kept),
    }
}

fn open_kept(folder: &Path, kept: &Path) -> Result<Repository, SourceError> {
    if !fs_err::exists(kept)? {
        let parent = kept.parent().unwrap_or(kept);
        fs_err::create_dir_all(parent)?;
        let staged = tempfile::tempdir_in(parent)?;
        let file = gix::init_bare(&staged)?.common_dir().join("config");
        let mut config = gix::config::File::from_path_no_includes(file.clone(), gix::config::Source::Local)?;
        config.set_raw_value(Core::BARE, "false")?;
        config.set_raw_value(Core::WORKTREE, folder.as_os_str().as_bytes().as_bstr())?;
        zirbana_filesystem::replace(&file, fs_err::metadata(&file)?.permissions().mode(), config.to_bstring().as_slice())?;
        match fs_err::rename(&staged, kept) {
            Err(error) if matches!(error.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists) => (),
            renamed => renamed?,
        }
    }
    Ok(gix::open(kept)?)
}

pub(super) fn overlay<'held>(source: &mut Repository, others: impl IntoIterator<Item = &'held PathBuf>) -> Result<TempDir, SourceError> {
    let (storage, staged) = bare(source.object_hash())?;
    let alternates = iter::chain([source.common_dir().to_owned()], others.into_iter().cloned()).map(|held| {
        let objects = fs_err::canonicalize(held.join("objects"))?;
        Ok([gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr()).as_ref().as_bytes(), b"\n"].concat())
    });
    fs_err::write(staged.objects_dir().join("info/alternates"), alternates.collect::<io::Result<Vec<_>>>()?.concat())?;
    source.objects = gix::open(storage.path())?.objects;
    Ok(storage)
}

// --- [WORKING_TREE]

pub(super) fn capture(repository: &Repository, folder: &Path) -> Result<Captured, SourceError> {
    let root = repository.workdir().map(fs_err::canonicalize).transpose()?;
    let prefix = root.and_then(|root| folder.strip_prefix(root).ok().map(Path::to_path_buf)).unwrap_or_default();
    let patterns = (!prefix.as_os_str().is_empty()).then(|| BString::from([b":(top)".as_slice(), prefix.as_os_str().as_bytes()].concat())).into_iter().collect::<Vec<_>>();
    let head = match repository.head()?.try_peel_to_id()? {
        Some(commit) => repository.find_commit(commit)?.tree_id()?.detach(),
        None => ObjectId::empty_tree(repository.object_hash()),
    };
    let (tree, refused) = write_tree(repository, patterns, head)?;
    Ok(Captured { tree, prefix, refused })
}

fn write_tree(repository: &Repository, patterns: Vec<BString>, head: ObjectId) -> Result<(ObjectId, Vec<(BString, Refusal)>), SourceError> {
    let index = repository.index_or_empty()?;
    let mut pathspec = repository.pathspec(false, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
    let mut attributes = repository.attributes_only(&index, Source::WorktreeThenIdMapping)?;
    let filter_cache = (*attributes).clone();
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut holds_lfs = |path: &BStr| Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(|matched| is_lfs(&matched)));
    let (mut refused, mut changed) = (Vec::new(), BTreeMap::new());
    for entry in index.entries() {
        let path = entry.path(&index);
        match (pathspec.is_included(path, Some(entry.mode.is_submodule())), entry.stage()) {
            (true, Stage::Base | Stage::Ours | Stage::Theirs) => refused.push((path.to_owned(), Refusal::Unmerged)),
            (true, Stage::Unconflicted) if matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE) && holds_lfs(path)? => {
                changed.insert(path.to_owned(), (Some(entry.mode), entry.flags.contains(Flags::SKIP_WORKTREE).then_some(entry.id)));
            }
            _ => (),
        }
    }
    refused.dedup();
    let mut editor = repository.edit_tree(head)?;
    repository.tree_index_status(&head, &index, None, TrackRenames::Disabled, |change, _, _| {
        match change.rhs_fields() {
            Some((location, _, mode, id)) => editor.upsert(location, mode.to_tree_entry_mode().map_or(EntryKind::Blob, EntryKind::from), id).map(drop)?,
            None => editor.remove(change.location()).map(drop)?,
        }
        Ok(Action::Continue(()))
    })?;
    let capabilities = repository.filesystem_options()?;
    let kind_of = |kind, entry: Option<Mode>| {
        let tracked = entry.and_then(|mode| mode.to_tree_entry_mode()).map(EntryKind::from);
        match (kind, tracked) {
            (EntryKind::Blob, Some(EntryKind::Link)) if !capabilities.symlink => EntryKind::Link,
            (EntryKind::Blob | EntryKind::BlobExecutable, tracked) if !capabilities.executable_bit => tracked.filter(|&mode| mode == EntryKind::BlobExecutable).unwrap_or(EntryKind::Blob),
            (kind, _) => kind,
        }
    };
    let modules = submodules::declared(repository)?;
    let ignored = modules.iter().filter_map(|(path, module)| module.ignore().map(|ignore| matches!(ignore, Some(Ignore::All)).then_some(path)).transpose()).collect::<Result<BTreeSet<_>, _>>()?;
    let mut pipeline = gix::filter::Pipeline::new(repository, filter_cache)?;
    let scan = if changed.is_empty() {
        IndexPersistedOrInMemory::Persisted(index.clone())
    } else {
        let mut scan = (**index).clone();
        for (entry, _) in scan.entries_mut_with_paths().filter(|(_, path)| changed.contains_key(*path)) {
            entry.flags.insert(Flags::SKIP_WORKTREE);
        }
        IndexPersistedOrInMemory::InMemory(scan)
    };
    let status = repository
        .status(Discard)?
        .index(scan)
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_submodules(gix::status::Submodule::Given { ignore: Ignore::None, check_dirty: false })
        .index_worktree_rewrites(None)
        .into_index_worktree_iter(patterns)?;
    for item in status {
        let (path, entry) = match item? {
            Item::Modification { rela_path, status: EntryStatus::Change(Change::SubmoduleModification(Status { checked_out_head_id, changes, .. })), .. } => {
                match checked_out_head_id {
                    Some(id) if changes.as_ref().is_none_or(Vec::is_empty) =>
                        if !ignored.contains(&rela_path) {
                            editor.upsert(&rela_path, EntryKind::Commit, id)?;
                        },
                    _ => refused.push((rela_path, Refusal::DirtySubmodule)),
                }
                continue;
            }
            Item::Modification { status: EntryStatus::NeedsUpdate(_) | EntryStatus::Conflict { .. }, .. } => continue,
            Item::Modification { entry, rela_path, .. } => (rela_path, Some(entry.mode)),
            Item::DirectoryContents { entry, .. } if entry.status == gix::dir::entry::Status::Untracked => (entry.rela_path, None),
            Item::DirectoryContents { .. } | Item::Rewrite { .. } => continue,
        };
        changed.insert(path, (entry, None));
    }
    for (path, (entry, sparse)) in changed {
        let large = if holds_lfs(path.as_bstr())? { repository.workdir_path(&path) } else { None };
        let object = match large.map(|file| (fs_err::symlink_metadata(&file), file)) {
            Some((Ok(metadata), file)) if metadata.is_file() => {
                let bytes = fs_err::read(file)?;
                if lfs_pointer(&bytes) {
                    refused.push((path, Refusal::LfsPointer));
                    continue;
                }
                Some((repository.write_blob(bytes)?.detach(), if metadata.permissions().mode() & 0o100 == 0 { EntryKind::Blob } else { EntryKind::BlobExecutable }))
            }
            Some((Err(absent), _)) if let Some(id) = sparse.filter(|_| absent.kind() == ErrorKind::NotFound) => {
                refused.extend(lfs_pointer(&repository.find_blob(id)?.data).then_some((path, Refusal::LfsPointer)));
                continue;
            }
            Some((Ok(_) | Err(_), _)) | None => pipeline.worktree_file_to_object(path.as_ref(), &index)?.map(|(id, kind, _)| (id, kind)),
        };
        match object {
            Some((id, kind)) => drop(editor.upsert(&path, kind_of(kind, entry), id)?),
            None if editor.get(&path).is_none_or(|existing| !existing.mode().is_tree()) => drop(editor.remove(&path)?),
            None => (),
        }
    }
    Ok((editor.write()?.detach(), refused))
}

pub(super) fn lfs_pointers(repository: &Repository, tree: ObjectId) -> Result<Vec<(BString, Refusal)>, SourceError> {
    let index = repository.index_from_tree(&tree)?;
    let mut attributes = repository.attributes_only(&index, Source::IdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut pointers = Vec::new();
    for entry in index.entries().iter().filter(|entry| matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE)) {
        let path = entry.path(&index);
        let is_lfs = attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(|matched| is_lfs(&matched));
        if is_lfs && lfs_pointer(&repository.find_blob(entry.id)?.data) {
            pointers.push((path.to_owned(), Refusal::LfsPointer));
        }
    }
    Ok(pointers)
}

fn is_lfs(matched: &gix::attrs::search::Match<'_>) -> bool { matched.assignment.state == gix::attrs::StateRef::Value("lfs".into()) }

fn lfs_pointer(bytes: &[u8]) -> bool {
    const POINTER_LIMIT: usize = 1024;
    str::from_utf8(bytes).ok().filter(|text| text.len() < POINTER_LIMIT && text.ends_with('\n')).is_some_and(|text| {
        let mut lines = text.lines();
        matches!(lines.next(), Some("version https://git-lfs.github.com/spec/v1" | "version https://hawser.github.com/spec/v1"))
            && lines.clone().filter_map(|line| line.strip_prefix("oid sha256:")).any(|value| value.parse::<Sha256Digest>().is_ok())
            && lines.filter_map(|line| line.strip_prefix("size ")).any(|value| value.parse::<u64>().is_ok())
    })
}
