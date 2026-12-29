use core::convert::identity;
use core::sync::atomic::AtomicBool;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{panic, thread};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::walk::{Action, Delegate, ForDeletionMode};
use gix::dir::{EntryRef, entry};
use gix::index::entry::Stat;
use gix::index::entry::stat::Time;
use gix::index::{AccelerateLookup, State};
use gix::progress::Discard;
use gix::status::index_worktree::Options;
use gix::status::plumbing::index_as_worktree::traits::{CompareBlobs, ReadData, SubmoduleStatus};
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::plumbing::index_as_worktree_with_renames::{Entry, Recorder};
use gix::{ObjectId, Repository};
use itertools::{Either, Itertools};
use zirbana_filesystem::existing;

use crate::source::git::reader::Reader;
use crate::source::snapshot::File;
use crate::source::{Refusal, SourceError, Unavailable, path_from_bytes, relative_path};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct WorktreeFile {
    pub(super) path: BString,
    pub(super) name: BString,
    pub(super) tracked: Option<File>,
}

// --- [READINGS]

pub(super) struct Reading {
    pub(super) file: WorktreeFile,
    pub(super) content: Result<Option<(Stat, File)>, Refusal>,
}

impl Reading {
    pub(super) fn content(&self) -> (BString, Result<Option<File>, Unavailable>) { (self.file.name.clone(), self.content.map(|content| content.map(|(_, file)| file)).map_err(Unavailable::from)) }
}

#[derive(Default)]
pub(super) struct Readings {
    settled: Time,
    objects: BTreeMap<BString, (Stat, ObjectId)>,
}

impl Readings {
    pub(super) fn new<'capture>(settled: Time, readings: impl Iterator<Item = &'capture Reading>) -> Self {
        let objects = readings.filter_map(|Reading { file, content }| content.ok().flatten().map(|(stat, object)| (file.path.clone(), (stat, object.id))));
        Self { settled, objects: objects.collect() }
    }

    pub(super) fn object(&self, path: &BStr, stat: &Stat) -> Option<ObjectId> {
        self.objects.get(path).filter(|(known, _)| known == stat && stat.mtime.max(stat.ctime) < self.settled).map(|(_, object)| *object)
    }
}

// --- [STATUS]

#[derive(Default)]
pub(super) struct Status {
    pub(super) contents: BTreeMap<BString, Result<Option<File>, Unavailable>>,
    pub(super) files: Vec<WorktreeFile>,
    pub(super) repositories: BTreeMap<BString, Option<ObjectId>>,
    pub(super) folders: BTreeSet<PathBuf>,
}

#[derive(Clone, Copy)]
pub(super) struct Worktree<'capture> {
    pub(super) repository: &'capture Repository,
    pub(super) index: &'capture State,
    pub(super) root: &'capture Path,
    pub(super) prefix: &'capture BStr,
}

impl Worktree<'_> {
    pub(super) fn status<S: Clone + Default + Send>(
        self,
        compare: impl CompareBlobs<Output = ()> + Clone + Send,
        submodules: impl SubmoduleStatus<Output = S> + Clone + Send,
    ) -> Result<Status, SourceError> {
        let Self { repository, index, root, prefix } = self;
        let pattern = |magic: &str, path: &BStr| BString::from([b":(top,literal".as_slice(), magic.as_bytes(), b")", path.as_bytes()].concat());
        let within = (!prefix.is_empty()).then(|| pattern("", prefix));
        let interrupt = AtomicBool::new(false);
        let spellings = repository.filesystem_options()?.ignore_case.then(|| index.prepare_icase_backing());
        let mut walk = Walk { index, root, spellings, status: Status::default() };
        repository.dirwalk(index, within.clone(), &interrupt, repository.dirwalk_options()?, &mut walk)?;
        let mut status = walk.status;
        let patterns = within.into_iter().chain(status.contents.keys().map(|closed| pattern(",exclude", closed.as_bstr())));
        let mut tracked = Recorder::default();
        repository.index_worktree_status(index, patterns, &mut tracked, compare, submodules, &mut Discard, &interrupt, Options::default())?;

        let (contents, files): (Vec<(_, Result<_, Unavailable>)>, Vec<_>) = tracked
            .records
            .into_iter()
            .filter_map(|record| match record {
                Entry::Modification { rela_path, status: EntryStatus::Change(Change::Removed), .. } => Some(Either::Left((rela_path.to_owned(), Ok(None)))),
                Entry::Modification { rela_path, status: EntryStatus::Conflict { .. }, .. } => Some(Either::Left((rela_path.to_owned(), Err(Refusal::Unmerged.into())))),
                Entry::Modification { entry, rela_path, status: EntryStatus::Change(_) | EntryStatus::IntentToAdd, .. } =>
                    Some(Either::Right(WorktreeFile { path: rela_path.to_owned(), name: rela_path.to_owned(), tracked: File::indexed(entry) })),
                Entry::Modification { status: EntryStatus::NeedsUpdate(_), .. } | Entry::DirectoryContents { .. } | Entry::Rewrite { .. } => None,
            })
            .partition_map(identity);
        status.contents.extend(contents);
        status.files.extend(files);
        let links = index.entries().iter().filter(|entry| entry.mode.is_submodule()).map(|entry| (entry.path(index), entry.id));
        let links = links.filter(|(path, _)| relative_path(prefix, path).is_some() && !status.contents.contains_key(*path));
        status.repositories.extend(links.map(|(path, commit)| (path.to_owned(), Some(commit))));
        Ok(status)
    }

    pub(super) fn read(
        self,
        files: &[WorktreeFile],
        readings: &Readings,
        read: impl Fn(&mut Reader<'_>, &WorktreeFile) -> Result<Option<Reading>, SourceError> + Sync,
    ) -> Result<Vec<Reading>, SourceError> {
        const MIN_CHUNK_SIZE: usize = 500;
        let Self { repository, index, root, .. } = self;
        let (shared, chunk_size) = (repository.clone().into_sync(), files.len().div_ceil(gix::parallel::num_threads(None)).max(MIN_CHUNK_SIZE));
        let read_chunk = &|files: &[WorktreeFile]| {
            let local = shared.to_thread_local();
            let mut reader = Reader::new(&local, index, root, readings)?;
            let contents = files.iter().filter_map(|file| {
                read(&mut reader, file).unwrap_or_else(|error| {
                    tracing::warn!(path = %file.path, %error, "could not read a source file");
                    Some(Reading { file: file.clone(), content: Err(Refusal::Unreadable) })
                })
            });
            Ok::<_, SourceError>(contents.collect::<Vec<_>>())
        };
        thread::scope(|scope| {
            let running = files.chunks(chunk_size).map(|files| scope.spawn(move || read_chunk(files))).collect::<Box<[_]>>();
            running.into_iter().map(|running| running.join().unwrap_or_else(|panicked| panic::resume_unwind(panicked))).flatten_ok().collect()
        })
    }
}

struct Walk<'capture> {
    index: &'capture State,
    root: &'capture Path,
    spellings: Option<AccelerateLookup<'capture>>,
    status: Status,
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
        let path = entry.rela_path.into_owned();
        let name = self.spelling(path.as_bstr()).unwrap_or_else(|| path.clone());
        match entry.disk_kind {
            Some(entry::Kind::Repository) if !self.status.contents.contains_key(&path) => self.status.repositories.extend([(path, None)]),
            Some(entry::Kind::Repository | entry::Kind::Directory) => (),
            Some(entry::Kind::Untrackable | entry::Kind::File | entry::Kind::Symlink) | None => self.status.files.push(WorktreeFile { path, name, tracked: None }),
        }
        Action::Continue(())
    }

    fn can_recurse(&mut self, entry: EntryRef<'_>, for_deletion: Option<ForDeletionMode>, worktree_root_is_repository: bool) -> bool {
        let is_walked = entry.status.can_recurse(entry.disk_kind, entry.pathspec_match, for_deletion, worktree_root_is_repository);
        let folder = self.root.components().chain(path_from_bytes(&entry.rela_path).components()).collect::<PathBuf>();
        let is_closed = is_walked && existing(fs_err::read_dir(folder.join("."))).is_err();
        self.status.contents.extend(is_closed.then(|| (entry.rela_path.into_owned(), Err(Refusal::Unreadable.into()))));
        self.status.folders.extend((is_walked && !is_closed).then_some(folder));
        is_walked && !is_closed
    }
}

#[derive(Clone, Copy)]
pub(super) struct StatAlone;

impl CompareBlobs for StatAlone {
    type Output = ();

    fn compare_blobs<'data>(&mut self, _: &gix::index::Entry, _: u64, _: impl ReadData<'data>, _: &mut Vec<u8>) -> gix::Result<Option<()>> { Ok(Some(())) }
}

impl SubmoduleStatus for StatAlone {
    type Output = ();

    fn status(&mut self, _: &gix::index::Entry, _: &BStr) -> gix::Result<Option<()>> { Ok(None) }
}
