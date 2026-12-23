use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::config::tree::Core;
use gix::diff::index::Action;
use gix::index::entry::{Mode, Stage};
use gix::object::tree::EntryKind;
use gix::progress::Discard;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::submodule::Status;
use gix::submodule::config::Ignore;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};
use tempfile::TempDir;

use crate::source::{Captured, Refusal, SourceError, submodules};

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

pub(super) fn overlay(source: &mut Repository) -> Result<TempDir, SourceError> {
    let storage = tempfile::tempdir()?;
    let options = gix::create::Options { object_hash: Some(source.object_hash()), ..gix::create::Options::default() };
    let staged = gix::ThreadSafeRepository::init(storage.path(), gix::create::Kind::Bare, options)?;
    let objects = fs_err::canonicalize(source.common_dir().join("objects"))?;
    let alternate = gix::quote::ansi_c::quote(objects.as_os_str().as_bytes().as_bstr());
    fs_err::write(staged.objects_dir().join("info/alternates"), [alternate.as_ref().as_bytes(), b"\n"].concat())?;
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
    Ok(Captured { tree, prefix, refused, submodules: submodules::checkouts(repository)? })
}

fn write_tree(repository: &Repository, patterns: Vec<BString>, head: ObjectId) -> Result<(ObjectId, Vec<(BString, Refusal)>), SourceError> {
    let index = repository.index_or_empty()?;
    let mut pathspec = repository.pathspec(false, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
    let mut attributes = repository.attributes_only(&index, Source::WorktreeThenIdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut is_lfs = |path: &BStr| {
        let lfs = |matched: gix::attrs::search::Match<'_>| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into());
        Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(lfs))
    };
    let unreadable = index.entries().iter().map(|entry| {
        let path = entry.path(&index);
        let reason = match (pathspec.is_included(path, Some(entry.mode.is_submodule())), entry.stage()) {
            (true, _) => is_lfs(path)?.then_some(Refusal::LfsPointer),
            (false, Stage::Unconflicted) => None,
            (false, Stage::Base | Stage::Ours | Stage::Theirs) => Some(Refusal::Unmerged),
        };
        Ok::<_, gix::Error>(reason.map(|reason| (path.to_owned(), reason)))
    });
    let mut refused = unreadable.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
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
    let mut pipeline = gix::filter::Pipeline::new(repository, repository.attributes_only(&index, Source::WorktreeThenIdMapping)?.detach())?;
    let status = repository
        .status(Discard)?
        .index(gix::worktree::IndexPersistedOrInMemory::Persisted(index.clone()))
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
            Item::Modification { status: EntryStatus::NeedsUpdate(_), .. } => continue,
            Item::Modification { entry, rela_path, .. } => (rela_path, Some(entry.mode)),
            Item::DirectoryContents { entry, .. } if entry.status == gix::dir::entry::Status::Untracked => (entry.rela_path, None),
            Item::DirectoryContents { .. } | Item::Rewrite { .. } => continue,
        };
        if is_lfs(path.as_bstr())? {
            refused.extend(entry.is_none().then_some((path, Refusal::LfsPointer)));
        } else if let Some((id, kind, _)) = pipeline.worktree_file_to_object(path.as_ref(), &index)? {
            editor.upsert(&path, kind_of(kind, entry), id)?;
        } else if editor.get(&path).is_none_or(|existing| !existing.mode().is_tree()) {
            editor.remove(&path)?;
        }
    }
    Ok((editor.write()?.detach(), refused))
}
