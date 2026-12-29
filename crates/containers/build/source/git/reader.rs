use std::io;
use std::path::Path;

use gix::attrs::StateRef;
use gix::attrs::search::Outcome;
use gix::bstr::{BStr, ByteSlice};
use gix::filter::Pipeline;
use gix::index::State;
use gix::index::entry::{Mode, Stat};
use gix::index::fs::Metadata;
use gix::object::tree::{EntryKind, EntryMode};
use gix::prelude::Write;
use gix::worktree::stack::state::attributes::Source;
use gix::{AttributeStack, ObjectId, Repository};
use zirbana_filesystem::existing;

use crate::source::git::worktree::{Readings, WorktreeFile};
use crate::source::snapshot::File;
use crate::source::{Refusal, SourceError, path_from_bytes};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Reader<'capture> {
    repository: &'capture Repository,
    index: &'capture State,
    root: &'capture Path,
    readings: &'capture Readings,
    has_symlinks: bool,
    has_executable_bit: bool,
    pipeline: Pipeline<'capture>,
    attributes: AttributeStack<'capture>,
    filter: Outcome,
}

impl<'capture> Reader<'capture> {
    pub(super) fn new(repository: &'capture Repository, index: &'capture State, root: &'capture Path, readings: &'capture Readings) -> Result<Self, SourceError> {
        let attributes = || repository.attributes_only(index, Source::WorktreeThenIdMapping);
        let pipeline = Pipeline::new(repository, attributes()?.detach())?;
        let attributes = attributes()?;
        let filter = attributes.selected_attribute_matches(["filter"]);
        let supported = repository.filesystem_options()?;
        Ok(Self { repository, index, root, readings, has_symlinks: supported.symlink, has_executable_bit: supported.executable_bit, pipeline, attributes, filter })
    }

    pub(super) fn object(&mut self, WorktreeFile { path, tracked, .. }: &WorktreeFile) -> Result<Option<(Stat, File)>, SourceError> {
        let place = self.root.join(path_from_bytes(path));
        let Some(metadata) = existing(Metadata::from_path_no_follow(&place))? else { return Ok(None) };
        let stat = Stat::from_fs(&metadata).map_err(io::Error::other)?;
        let id = match self.readings.object(path.as_bstr(), &stat) {
            None if metadata.is_file() && self.is_large(path.as_bstr())? => {
                let mut content = fs_err::File::open(&place)?;
                let size = content.metadata()?.len();
                Some(self.repository.objects.write_stream(gix::objs::Kind::Blob, size, &mut content)?)
            }
            None => self.pipeline.worktree_file_to_object(path.as_bstr(), self.index)?.map(|(id, ..)| id),
            known => known,
        };
        Ok(id.zip(self.kind(*tracked, &metadata)).map(|(id, kind)| (stat, File { kind, id })))
    }

    fn kind(&self, tracked: Option<File>, metadata: &Metadata) -> Option<EntryKind> {
        let mode = tracked.map_or(Mode::FILE, |file| Mode::from(EntryMode::from(file.kind)));
        let change = mode.change_to_match_fs(metadata, self.has_symlinks, self.has_executable_bit);
        change.map_or(mode, |change| change.apply(mode)).to_tree_entry_mode().map(|mode| mode.kind())
    }

    // --- [LARGE_FILES]

    pub(super) fn resolve(&mut self, file: &WorktreeFile) -> Result<Option<Result<Option<(Stat, File)>, Refusal>>, SourceError> {
        let Some(staged) = file.tracked else { return Ok(None) };
        let content = match self.pointer(file.path.as_bstr(), staged)? {
            None if self.repository.objects.exists_without_refresh(&staged.id) => return Ok(None),
            None => Err(Refusal::Unfetched),
            Some(_) => self.object(file)?.filter(|(_, content)| content.id != staged.id).map(Some).ok_or(Refusal::LfsPointer),
        };
        Ok(Some(content))
    }

    pub(super) fn is_smudged(&mut self, WorktreeFile { path, tracked, .. }: &WorktreeFile) -> Result<bool, SourceError> {
        let Some(content) = tracked.map(|file| self.pointer(path.as_bstr(), file)).transpose()?.flatten() else { return Ok(false) };
        let place = self.root.join(path_from_bytes(path));
        let is_same_kind = self.kind(*tracked, &Metadata::from_path_no_follow(&place)?) == tracked.map(|file| file.kind);
        Ok(is_same_kind && zirbana_filesystem::digest(fs_err::File::open(&place)?)? == content.as_slice())
    }

    fn pointer(&mut self, path: &BStr, file: File) -> Result<Option<ObjectId>, SourceError> {
        const SIZE_LIMIT: u64 = 1024;
        let is_candidate =
            matches!(file.kind, EntryKind::Blob | EntryKind::BlobExecutable) && self.is_large(path)? && self.repository.try_find_header(file.id)?.is_some_and(|header| header.size() < SIZE_LIMIT);
        let Some(blob) = is_candidate.then(|| self.repository.find_object(file.id)).transpose()? else { return Ok(None) };
        let fields = blob.data.strip_prefix(b"version https://git-lfs.github.com/spec/v1\n");
        let content = fields.and_then(|fields| fields.lines().find_map(|line| line.strip_prefix(b"oid sha256:")));
        Ok(content.and_then(|content| ObjectId::from_hex(content).ok()))
    }

    fn is_large(&mut self, path: &BStr) -> Result<bool, SourceError> {
        Ok(self.attributes.at_path(path_from_bytes(path), None)?.matching_attributes(&mut self.filter)
            && self.filter.iter_selected().any(|matched| matched.assignment.state == StateRef::Value("lfs".into())))
    }
}
