use core::iter;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::nonpoison::Mutex;
use std::{io, panic, thread};

use gix::attrs::StateRef;
use gix::attrs::search::Outcome;
use gix::bstr::ByteSlice;
use gix::filter::Pipeline;
use gix::index::entry::{Mode, Stat};
use gix::index::fs::Metadata;
use gix::object::tree::{EntryKind, EntryMode};
use gix::prelude::Write;
use gix::worktree::stack::state::attributes::Source;
use gix::{AttributeStack, ObjectId, Repository};
use itertools::Itertools;
use zirbana_filesystem::existing;

use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::File;
use crate::source::worktree::Worktree;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Content {
    File { file: File, stat: Stat },
    Folder(ObjectId),
    Absent,
    Refused(Refusal),
}

impl Content {
    pub(super) const fn entry(self) -> Option<File> {
        match self {
            Self::File { file, .. } => Some(file),
            Self::Folder(id) => Some(File { kind: EntryKind::Tree, id }),
            Self::Absent | Self::Refused(_) => None,
        }
    }

    pub(super) const fn reading(self) -> Option<(Stat, ObjectId)> { if let Self::File { file, stat } = self { Some((stat, file.id)) } else { None } }

    pub(super) const fn refusal(self) -> Option<Refusal> { if let Self::Refused(refusal) = self { Some(refusal) } else { None } }
}

pub(super) struct WorktreeFile {
    pub(super) path: PathBuf,
    pub(super) tracked: Option<File>,
}

pub(super) struct Reader<'worktree> {
    repository: &'worktree Repository,
    worktree: &'worktree Worktree,
    has_symlinks: bool,
    has_executable_bit: bool,
    pipeline: Pipeline<'worktree>,
    attributes: AttributeStack<'worktree>,
    filter: Outcome,
}

impl<'worktree> Reader<'worktree> {
    pub(super) fn each<T: Sync, R: Send>(repository: &Repository, worktree: &Worktree, items: &[T], read: impl Fn(&mut Reader<'_>, &T) -> R + Sync) -> Result<Vec<R>, SourceError> {
        const CHUNK_SIZE: usize = 16;
        let (shared, chunks) = (repository.clone().into_sync(), Mutex::new(items.chunks(CHUNK_SIZE)));
        let read_chunks = || {
            let repository = shared.to_thread_local();
            let mut reader = Reader::new(&repository, worktree)?;
            let items = iter::from_fn(|| chunks.lock().next()).flatten();
            Ok::<_, SourceError>(items.map(|item| read(&mut reader, item)).collect::<Vec<_>>())
        };
        thread::scope(|scope| {
            let threads = items.len().div_ceil(CHUNK_SIZE).min(gix::parallel::num_threads(None));
            let running = iter::repeat_with(|| scope.spawn(read_chunks)).take(threads).collect::<Box<[_]>>();
            running.into_iter().map(|running| running.join().unwrap_or_else(|panicked| panic::resume_unwind(panicked))).flatten_ok().collect()
        })
    }

    fn new(repository: &'worktree Repository, worktree: &'worktree Worktree) -> Result<Self, SourceError> {
        let attributes = || repository.attributes_only(&worktree.index, Source::WorktreeThenIdMapping);
        let pipeline = Pipeline::new(repository, attributes()?.detach())?;
        let attributes = attributes()?;
        let filter = attributes.selected_attribute_matches(["filter"]);
        let supported = repository.filesystem_options()?;
        Ok(Self { repository, worktree, has_symlinks: supported.symlink, has_executable_bit: supported.executable_bit, pipeline, attributes, filter })
    }

    pub(super) fn read(&mut self, WorktreeFile { path, tracked }: &WorktreeFile, unchanged: impl FnOnce(&Stat) -> Option<ObjectId>) -> Result<Content, SourceError> {
        let (place, name) = (self.worktree.folder.join(path), self.worktree.prefix.join(path));
        let Some(metadata) = existing(Metadata::from_path_no_follow(&place))? else { return Ok(Content::Absent) };
        let stat = Stat::from_fs(&metadata).map_err(io::Error::other)?;
        let unchanged = unchanged(&stat);
        let id = match unchanged {
            None if metadata.is_file() && self.is_large(&name)? => Some(self.repository.objects.write_stream(gix::objs::Kind::Blob, metadata.len(), &mut fs_err::File::open(&place)?)?),
            None => self.pipeline.worktree_file_to_object(name.as_os_str().as_bytes().as_bstr(), &self.worktree.index)?.map(|(id, ..)| id),
            Some(_) => unchanged,
        };
        let Some(file) = id.zip(self.kind(*tracked, &metadata)).map(|(id, kind)| File { kind, id }) else { return Ok(Content::Absent) };
        let refusal = match unchanged {
            Some(_) => None,
            None => self.refusal(path, file)?,
        };
        Ok(refusal.map_or(Content::File { file, stat }, Content::Refused))
    }

    pub(super) fn refusal(&mut self, path: &Path, File { kind, id }: File) -> Result<Option<Refusal>, SourceError> {
        const POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
        const POINTER_LIMIT: u64 = 1024;
        let is_pointer = match kind {
            EntryKind::Commit | EntryKind::Tree => return Ok(None),
            EntryKind::Link => false,
            EntryKind::Blob | EntryKind::BlobExecutable =>
                self.is_large(&self.worktree.prefix.join(path))?
                    && self.repository.try_find_header(id)?.is_some_and(|header| header.size() < POINTER_LIMIT)
                    && self.repository.find_object(id)?.data.starts_with(POINTER),
        };
        let is_fetched = self.repository.objects.exists_without_refresh(&id);
        Ok(is_pointer.then_some(Refusal::LfsPointer).or_else(|| (!is_fetched).then_some(Refusal::Unfetched)))
    }

    fn kind(&self, tracked: Option<File>, metadata: &Metadata) -> Option<EntryKind> {
        let mode = tracked.map_or(Mode::FILE, |file| Mode::from(EntryMode::from(file.kind)));
        let change = mode.change_to_match_fs(metadata, self.has_symlinks, self.has_executable_bit);
        change.map_or(mode, |change| change.apply(mode)).to_tree_entry_mode().map(|mode| mode.kind())
    }

    fn is_large(&mut self, name: &Path) -> Result<bool, SourceError> {
        let is_filtered = self.attributes.at_path(name, None)?.matching_attributes(&mut self.filter);
        Ok(is_filtered && self.filter.iter_selected().any(|matched| matched.assignment.state == StateRef::Value("lfs".into())))
    }
}
