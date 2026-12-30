use core::convert::identity;
use core::iter;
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
use itertools::{Either, Itertools};
use rustix::fs::{Access, access};
use rustix::io::Errno;

use crate::source::reader::{Content, WorktreeFile};
use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::{File, path_from_bytes};
use crate::source::worktree::Worktree;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Status {
    pub(super) worktree: Worktree,
    pub(super) contents: BTreeMap<PathBuf, Content>,
    pub(super) files: BTreeMap<PathBuf, WorktreeFile>,
    pub(super) folders: BTreeSet<PathBuf>,
    pub(super) excludes: Stack,
    pub(super) nested: BTreeMap<PathBuf, Result<Self, Refusal>>,
}

impl Status {
    pub(super) fn read(worktree: Worktree) -> Result<Self, SourceError> {
        let repository = worktree.repository.to_thread_local();
        let Worktree { index, folder, prefix, .. } = &worktree;
        let pattern = |magic: &str, path: &Path| BString::from([b":(top,literal".as_slice(), magic.as_bytes(), b")", path.as_os_str().as_bytes()].concat());
        let within = (!prefix.as_os_str().is_empty()).then(|| pattern("", prefix));
        let interrupt = AtomicBool::new(false);
        let root = folder.ancestors().nth(prefix.components().count()).unwrap_or(folder);
        let (mut files, mut folders, closed, repositories, excludes) = {
            let mut walk = Walk { index, root, prefix, spellings: repository.filesystem_options()?.ignore_case.then(|| index.prepare_icase_backing()), .. };
            let excludes = repository.dirwalk(index, within.clone(), &interrupt, repository.dirwalk_options()?, &mut walk)?.excludes.detach();
            let Walk { files, folders, closed, repositories, .. } = walk;
            (files, folders, closed, repositories, excludes)
        };

        let patterns = within.into_iter().chain(closed.iter().map(|path| pattern(",exclude", &prefix.join(path))));
        let mut tracked = Recorder::default();
        repository.index_worktree_status(index, patterns, &mut tracked, StatAlone, StatAlone, &mut Discard, &interrupt, Options::default())?;
        let changes = tracked.records.into_iter().filter_map(|record| match record {
            Entry::Modification { entry, rela_path, status, .. } => {
                let path = path_from_bytes(rela_path).strip_prefix(prefix).ok()?.to_owned();
                match status {
                    EntryStatus::Change(Change::Removed) => Some(Either::Left((path, Content::Absent))),
                    EntryStatus::Conflict { .. } => Some(Either::Left((path, Content::Refused(Refusal::Unmerged)))),
                    EntryStatus::Change(_) | EntryStatus::IntentToAdd => Some(Either::Right((path.clone(), WorktreeFile { path, tracked: File::indexed(entry) }))),
                    EntryStatus::NeedsUpdate(_) => None,
                }
            }
            Entry::DirectoryContents { .. } | Entry::Rewrite { .. } => None,
        });
        let (mut contents, edited): (BTreeMap<_, _>, Vec<_>) = changes.partition_map(identity);
        files.extend(edited);

        let links = index.entries().iter().filter(|entry| entry.mode.is_submodule()).filter_map(|entry| path_from_bytes(entry.path(index)).strip_prefix(prefix).ok());
        let links = repositories.iter().map(PathBuf::as_path).chain(links).filter(|path| !closed.iter().any(|closed| path.starts_with(closed)));
        let nested = links.collect::<BTreeSet<_>>().into_iter().map(|path| (path.to_owned(), Self::nested(&worktree, path))).collect::<BTreeMap<_, _>>();
        folders.extend(nested.iter().filter(|(_, status)| status.is_err()).map(|(path, _)| folder.join(path)));
        contents.extend(closed.into_iter().map(|path| (path, Content::Refused(Refusal::UnreadableFolder))));
        Ok(Self { worktree, contents, files, folders, excludes, nested })
    }

    fn nested(outer: &Worktree, path: &Path) -> Result<Self, Refusal> {
        let status = outer.nested(path).and_then(|worktree| worktree.map(Self::read).transpose());
        status.map_err(Refusal::UnreadableFolder.logged(path))?.ok_or(Refusal::Uninitialized)
    }

    pub(super) fn databases(&self) -> Vec<PathBuf> {
        let nested = self.nested.values().flatten().flat_map(Self::databases);
        iter::once(self.worktree.repository.objects_dir().to_owned()).chain(nested).collect()
    }
}

struct Walk<'worktree> {
    index: &'worktree State,
    root: &'worktree Path,
    prefix: &'worktree Path,
    spellings: Option<AccelerateLookup<'worktree>>,
    files: BTreeMap<PathBuf, WorktreeFile> = BTreeMap::new(),
    folders: BTreeSet<PathBuf> = BTreeSet::new(),
    closed: BTreeSet<PathBuf> = BTreeSet::new(),
    repositories: BTreeSet<PathBuf> = BTreeSet::new(),
}

impl Walk<'_> {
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
                self.files.insert(name, WorktreeFile { path, tracked: None });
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
        self.closed.extend(is_closed.then(|| path.strip_prefix(self.prefix).map_or_default(Path::to_owned)));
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
