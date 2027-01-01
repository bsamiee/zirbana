use core::sync::atomic::AtomicBool;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::walk::{Action, Delegate, ForDeletionMode};
use gix::dir::{EntryRef, entry};
use gix::index::{AccelerateLookup, State};
use gix::progress::Discard;
use gix::status::index_worktree::Options;
use gix::status::plumbing::index_as_worktree::traits::{CompareBlobs, ReadData, SubmoduleStatus};
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::plumbing::index_as_worktree_with_renames::{Entry, Recorder};
use gix::worktree::Stack;
use rustix::fs::{Access, access};
use rustix::io::Errno;

use crate::source::reader::WorktreeFile;
use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::{File, path_from_bytes};
use crate::source::worktree::Worktree;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Walk<'worktree> {
    index: &'worktree State,
    root: &'worktree Path,
    prefix: &'worktree Path,
    spellings: Option<AccelerateLookup<'worktree>>,
    pub(super) files: BTreeMap<PathBuf, Result<Option<WorktreeFile>, Refusal>> = BTreeMap::new(),
    pub(super) folders: BTreeSet<PathBuf> = BTreeSet::new(),
    pub(super) repositories: BTreeSet<PathBuf> = BTreeSet::new(),
}

impl<'worktree> Walk<'worktree> {
    pub(super) fn read(Worktree { repository, index, folder, prefix, .. }: &'worktree Worktree) -> Result<(Self, Stack), SourceError> {
        let repository = repository.to_thread_local();
        let pattern = |magic: &str, path: &Path| BString::from([b":(top,literal".as_slice(), magic.as_bytes(), b")", path.as_os_str().as_bytes()].concat());
        let within = (!prefix.as_os_str().is_empty()).then(|| pattern("", prefix));
        let interrupt = AtomicBool::new(false);
        let root = folder.ancestors().nth(prefix.components().count()).unwrap_or(folder);
        let mut walk = Self { index, root, prefix, spellings: repository.filesystem_options()?.ignore_case.then(|| index.prepare_icase_backing()), .. };
        let excludes = repository.dirwalk(index, within.clone(), &interrupt, repository.dirwalk_options()?, &mut walk)?.excludes.detach();

        let closed = walk.files.iter().filter(|(_, file)| file.is_err()).map(|(path, _)| path.clone()).collect::<Vec<_>>();
        let patterns = within.into_iter().chain(closed.iter().map(|path| pattern(",exclude", &prefix.join(path))));
        let mut tracked = Recorder::default();
        repository.index_worktree_status(index, patterns, &mut tracked, StatAlone, StatAlone, &mut Discard, &interrupt, Options::default())?;
        walk.files.extend(tracked.records.into_iter().filter_map(|record| {
            let Entry::Modification { entry, rela_path, status, .. } = record else { return None };
            let path = path_from_bytes(rela_path).strip_prefix(prefix).ok()?.to_owned();
            let file = match status {
                EntryStatus::Change(Change::Removed) => Ok(None),
                EntryStatus::Conflict { .. } => Err(Refusal::Unmerged),
                EntryStatus::Change(_) | EntryStatus::IntentToAdd => Ok(Some(WorktreeFile { path: path.clone(), tracked: File::indexed(entry), .. })),
                EntryStatus::NeedsUpdate(_) => return None,
            };
            Some((path, file))
        }));

        let submodules = index.entries().iter().filter(|entry| entry.mode.is_submodule());
        walk.repositories.extend(submodules.filter_map(|entry| path_from_bytes(entry.path(index)).strip_prefix(prefix).map(Path::to_owned).ok()));
        walk.repositories.retain(|path| !closed.iter().any(|closed| path.starts_with(closed)));
        Ok((walk, excludes))
    }

    fn spelling(&self, path: &BStr) -> Option<BString> {
        path.rfind_iter("/").find_map(|end| {
            let folder = self.index.entry_closest_to_directory_or_directory_icase(path.get(..end)?.as_bstr(), true, self.spellings.as_ref()?)?;
            Some(BString::from([folder.path(self.index).get(..end)?, path.get(end..)?].concat()))
        })
    }
}

impl Delegate for Walk<'_> {
    fn emit(&mut self, entry: EntryRef<'_>, _: Option<entry::Status>) -> Action {
        let path = path_from_bytes(&entry.rela_path).strip_prefix(self.prefix).map_or_default(Path::to_owned);
        match entry.disk_kind {
            Some(entry::Kind::File | entry::Kind::Symlink) | None => {
                let spelling = self.spelling(&entry.rela_path);
                let name = spelling.and_then(|name| path_from_bytes(&name).strip_prefix(self.prefix).map(Path::to_owned).ok()).unwrap_or_else(|| path.clone());
                self.files.insert(name, Ok(Some(WorktreeFile { path, tracked: None, .. })));
            }
            Some(entry::Kind::Repository) => drop(self.repositories.insert(path)),
            Some(entry::Kind::Directory | entry::Kind::Untrackable) => (),
        }
        Action::Continue(())
    }

    fn can_recurse(&mut self, entry: EntryRef<'_>, for_deletion: Option<ForDeletionMode>, worktree_root_is_repository: bool) -> bool {
        let is_ignored = matches!(entry.status, entry::Status::Ignored(_));
        let is_walked = !is_ignored && entry.status.can_recurse(entry.disk_kind, entry.pathspec_match, for_deletion, worktree_root_is_repository);
        let path = path_from_bytes(&entry.rela_path);
        let folder = self.root.components().chain(path.components()).collect::<PathBuf>();
        let is_closed = is_walked && access(&folder, Access::READ_OK | Access::EXEC_OK) == Err(Errno::ACCESS);
        self.files.extend(is_closed.then(|| (path.strip_prefix(self.prefix).map_or_default(Path::to_owned), Err(Refusal::UnreadableFolder))));
        self.folders.extend((is_walked && !is_closed).then_some(folder));
        is_walked && !is_closed
    }
}

#[derive(Clone, Copy)]
struct StatAlone;

impl CompareBlobs for StatAlone {
    type Output = ();

    fn compare_blobs<'data>(&mut self, _: &gix::index::Entry, _: u64, _: impl ReadData<'data>, _: &mut Vec<u8>) -> gix::Result<Option<()>> { Ok(Some(())) }
}

impl SubmoduleStatus for StatAlone {
    type Output = ();

    fn status(&mut self, _: &gix::index::Entry, _: &BStr) -> gix::Result<Option<()>> { Ok(None) }
}
