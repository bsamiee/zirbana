use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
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

pub(super) type Content = Result<Option<(File, Stat)>, Refusal>;

pub(super) struct WorktreeFile {
    pub(super) path: PathBuf,
    pub(super) tracked: Option<File>,
    pub(super) absent: Content = Ok(None),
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

impl Reader<'_> {
    pub(super) fn each<T: Sync, R: Send>(repository: &Repository, worktree: &Worktree, items: &[T], read: impl Fn(&mut Reader<'_>, &T) -> R + Sync) -> Result<Vec<R>, SourceError> {
        const SMALLEST_CHUNK: usize = 16;
        let (shared, chunks) = (repository.clone().into_sync(), items.chunks(items.len().div_ceil(gix::parallel::num_threads(None)).max(SMALLEST_CHUNK)));
        let read_chunk = |chunk: &[T]| {
            let repository = &shared.to_thread_local();
            let attributes = || repository.attributes_only(&worktree.index, Source::WorktreeThenIdMapping);
            let (pipeline, attributes) = (Pipeline::new(repository, attributes()?.detach())?, attributes()?);
            let filter = attributes.selected_attribute_matches(["filter"]);
            let supported = repository.filesystem_options()?;
            let mut reader = Reader { repository, worktree, has_symlinks: supported.symlink, has_executable_bit: supported.executable_bit, pipeline, attributes, filter };
            Ok::<_, SourceError>(chunk.iter().map(|item| read(&mut reader, item)).collect::<Vec<_>>())
        };
        thread::scope(|scope| {
            let running = chunks.map(|chunk| scope.spawn(move || read_chunk(chunk))).collect::<Vec<_>>();
            running.into_iter().map(|running| running.join().unwrap_or_else(|panicked| panic::resume_unwind(panicked))).flatten_ok().collect()
        })
    }

    pub(super) fn read(&mut self, WorktreeFile { path, tracked, absent }: &WorktreeFile, unchanged: impl FnOnce(&Stat) -> Option<ObjectId>) -> Result<Content, SourceError> {
        let (place, name) = (self.worktree.folder.join(path), self.worktree.prefix.join(path));
        let Some(metadata) = existing(Metadata::from_path_no_follow(&place))? else { return Ok(*absent) };
        let stat = Stat::from_fs(&metadata).map_err(io::Error::other)?;
        let unchanged = unchanged(&stat);
        let id = match unchanged {
            None if metadata.is_file() && self.is_large(&name)? => Some(self.repository.objects.write_stream(gix::objs::Kind::Blob, metadata.len(), &mut fs_err::File::open(&place)?)?),
            None => self.pipeline.worktree_file_to_object(name.as_os_str().as_bytes().as_bstr(), &self.worktree.index)?.map(|(id, ..)| id),
            Some(_) => unchanged,
        };
        let Some(file) = id.zip(self.kind(*tracked, &metadata)).map(|(id, kind)| File { kind, id }) else { return Ok(*absent) };
        let refusal = unchanged.map_or_else(|| self.refusal(path, file), |_| Ok(None))?;
        Ok(refusal.map_or(Ok(Some((file, stat))), Err))
    }

    pub(super) fn refusal(&mut self, path: &Path, File { kind, id }: File) -> Result<Option<Refusal>, SourceError> {
        const POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";
        const POINTER_LIMIT: u64 = 1024;
        let is_pointer = matches!(kind, EntryKind::Blob | EntryKind::BlobExecutable)
            && self.is_large(&self.worktree.prefix.join(path))?
            && self.repository.try_find_header(id)?.is_some_and(|header| header.size() < POINTER_LIMIT)
            && self.repository.find_object(id)?.data.starts_with(POINTER);
        let is_unfetched = !matches!(kind, EntryKind::Commit | EntryKind::Tree) && !self.repository.objects.exists_without_refresh(&id);
        Ok(is_pointer.then_some(Refusal::LfsPointer).or_else(|| is_unfetched.then_some(Refusal::Unfetched)))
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
