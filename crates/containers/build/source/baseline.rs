use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::nonpoison::Mutex;
use std::time::SystemTime;

use gix::bstr::{self, ByteSlice};
use gix::index::entry::stat::Time;
use gix::index::entry::{Flags, Mode, Stage, Stat};
use gix::object::tree::EntryKind;
use gix::worktree::Stack;
use gix::{ObjectId, Repository};
use jiff::{SignedDuration, Timestamp};

use crate::source::reader::{Content, Reader, WorktreeFile};
use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::{File, Store, difference, edit_tree, find, path_from_bytes};
use crate::source::status::Walk;
use crate::source::worktree::Worktree;

// --- [VALUES] --------------------------------------------------------------------------

const ATTRIBUTES: &str = ".gitattributes";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Baseline {
    worktree: Worktree,
    pub(super) tree: ObjectId,
    contents: BTreeMap<PathBuf, Content>,
    settled: Time,
    folders: BTreeSet<PathBuf>,
    excludes: Mutex<Stack>,
    conversion: ObjectId,
    committed: ObjectId,
    external: BTreeMap<PathBuf, (File, Refusal)>,
    nested: BTreeMap<PathBuf, Result<Self, Refusal>>,
}

impl Baseline {
    pub(crate) fn folders(&self) -> Vec<&Path> {
        let nested = self.nested.values().flatten().flat_map(Self::folders);
        self.folders.iter().chain(&self.worktree.git_dir).map(PathBuf::as_path).chain(nested).collect()
    }

    pub(crate) fn reads(&self, path: &Path) -> bool {
        const IGNORES: &str = ".gitignore";
        let git_dir = self.worktree.git_dir.as_deref();
        let is_rule = path.ends_with(ATTRIBUTES) || path.ends_with(IGNORES);
        let is_entry = path.parent().is_some_and(|folder| git_dir == Some(folder) || self.folders.contains(folder) && (is_rule || !self.ignores(path)));
        is_entry || git_dir == Some(path) || self.folders.contains(path) || self.nested.values().flatten().any(|nested| nested.reads(path))
    }

    pub(super) fn refusals(&self) -> impl Iterator<Item = (&PathBuf, Refusal)> { self.contents.iter().filter_map(|(path, content)| Some((path, content.err()?))) }

    fn object(&self, path: &Path, stat: &Stat) -> Option<ObjectId> {
        let (file, read) = self.contents.get(path)?.ok()??;
        (read == *stat && read.mtime.max(read.ctime) < self.settled).then_some(file.id)
    }

    fn has_index_of(&self, worktree: &Worktree) -> bool { worktree.index.checksum().is_some_and(|checksum| self.worktree.index.checksum() == Some(checksum)) }

    fn ignores(&self, path: &Path) -> bool {
        let Worktree { repository, index, folder, prefix, .. } = &self.worktree;
        let Ok(name) = path.strip_prefix(folder).map(|name| prefix.join(name)) else { return true };
        let name = name.as_os_str().as_bytes().as_bstr();
        let is_tracked = index.entry_by_path(name).is_some() || index.path_is_directory(name);
        let mode = fs_err::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()).then_some(Mode::DIR);
        !is_tracked && self.excludes.lock().at_entry(name, mode, &repository.to_thread_local()).is_ok_and(|platform| platform.is_excluded())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Worktree {
    pub(super) fn capture(self, store: &mut Store, earlier: Option<&Baseline>) -> Result<Baseline, SourceError> {
        const COARSEST_FILE_TIME: SignedDuration = SignedDuration::from_secs(2);
        let settled = Time::try_from(SystemTime::try_from(Timestamp::now() - COARSEST_FILE_TIME).map_err(io::Error::other)?).map_err(io::Error::other)?;
        let (Walk { files, mut folders, repositories, .. }, excludes) = Walk::read(&self)?;
        let nested = repositories.into_iter().map(|path| {
            let earlier = earlier.and_then(|earlier| earlier.nested.get(&path)?.as_ref().ok());
            let captured = self.nested(&path).and_then(|worktree| worktree.map(|worktree| worktree.capture(store, earlier)).transpose());
            let captured = captured.map_err(Refusal::UnreadableFolder.logged(&path)).and_then(|captured| captured.ok_or(Refusal::Uninitialized));
            (path, captured)
        });
        let nested = nested.collect::<BTreeMap<_, _>>();
        folders.extend(nested.iter().filter(|(_, captured)| captured.is_err()).map(|(path, _)| self.folder.join(path)));

        store.link(self.repository.objects_dir())?;
        let repository = store.attach(self.repository.to_thread_local());
        let conversion = self.conversion(&repository, &folders)?;
        let earlier = earlier.filter(|earlier| earlier.conversion == conversion);
        let committed = earlier.filter(|earlier| earlier.has_index_of(&self)).map_or_else(|| self.committed(&repository), |earlier| Ok(earlier.committed))?;
        let external = self.external(&repository, committed, earlier)?;
        let kept = external.iter().map(|(path, (file, refusal))| (path.clone(), Ok(Some(WorktreeFile { path: path.clone(), tracked: Some(*file), absent: Err(*refusal) }))));
        let files = kept.chain(files).collect::<BTreeMap<_, _>>().into_iter().collect::<Vec<_>>();
        let files = Reader::each(&repository, &self, &files, |reader, (path, file)| {
            let read = |file: &WorktreeFile| reader.read(file, |stat| earlier?.object(path, stat)).unwrap_or_else(|error| Err(Refusal::Unreadable.logged(&file.path)(error)));
            (path.clone(), file.as_ref().map_or_else(|refusal| Err(*refusal), |file| file.as_ref().map_or(Ok(None), read)))
        })?;

        let repositories = nested.iter().flat_map(|(path, captured)| {
            let content = captured.as_ref().map(|captured| Some((File { kind: EntryKind::Tree, id: captured.tree }, Stat::default()))).map_err(|refusal| *refusal);
            iter::once((path.clone(), content)).chain(captured.iter().flat_map(Baseline::refusals).map(move |(refused, refusal)| (path.join(refused), Err(refusal))))
        });
        let recorded = self.refusals.iter().filter_map(|(path, refusal)| Some((path.strip_prefix(&self.prefix).ok()?.to_owned(), Err(*refusal))));
        let contents = repositories.chain(files).chain(recorded).collect::<BTreeMap<_, Content>>();
        let tree = edit_tree(&repository, committed, contents.iter().map(|(path, content)| (path, content.ok().flatten().map(|(file, _)| file))))?;
        Ok(Baseline { worktree: self, tree, contents, settled, folders, excludes: Mutex::new(excludes), conversion, committed, external, nested })
    }

    fn conversion(&self, repository: &Repository, folders: &BTreeSet<PathBuf>) -> Result<ObjectId, SourceError> {
        let shared = repository.attribute_global_paths()?.into_iter().chain([repository.common_dir().join("info/attributes")]);
        let files = shared.chain(folders.iter().map(|folder| folder.join(ATTRIBUTES)));
        let files = files.filter_map(|file| fs_err::read(&file).ok().map(|content| [file.into_os_string().into_encoded_bytes(), content]));
        let indexed = self.index.entries().iter().map(|entry| (entry.path(&self.index), entry.id)).filter(|(path, _)| path.ends_with(ATTRIBUTES.as_bytes()));
        let settings = [self.folder.as_os_str().as_bytes().to_vec(), repository.config_snapshot().plumbing().to_bstring().into()];
        let parts = settings.into_iter().chain(files.chain(indexed.map(|(path, id)| [path.to_vec(), id.as_slice().to_vec()])).flatten());
        Ok(gix::objs::compute_hash(repository.object_hash(), gix::objs::Kind::Blob, &bstr::join("\0", parts))?)
    }

    fn committed(&self, repository: &Repository) -> Result<ObjectId, SourceError> {
        let empty = ObjectId::empty_tree(repository.object_hash());
        let staged = self.index.entries().iter().filter(|entry| entry.stage() == Stage::Unconflicted && !entry.flags.contains(Flags::INTENT_TO_ADD));
        let files = staged.filter_map(|entry| Some((path_from_bytes(entry.path(&self.index)), Some(File::indexed(entry)?))));
        let known = self.tree.or_else(|| self.index.tree().filter(|cached| cached.num_entries.is_some()).map(|cached| cached.id));
        let whole = known.map_or_else(|| edit_tree(repository, empty, files), Ok)?;
        Ok(find(repository, whole, &self.prefix)?.filter(|folder| folder.kind == EntryKind::Tree).map_or(empty, |folder| folder.id))
    }

    fn external(&self, repository: &Repository, committed: ObjectId, earlier: Option<&Baseline>) -> Result<BTreeMap<PathBuf, (File, Refusal)>, SourceError> {
        let changes = difference(repository, earlier.map_or_else(|| ObjectId::empty_tree(committed.kind()), |earlier| earlier.committed), committed)?;
        let entered = changes.iter().filter_map(|(path, file)| Some((path, (*file)?))).collect::<Vec<_>>();
        let entered = Reader::each(repository, self, &entered, |reader, &(path, file)| {
            let refusal = reader.refusal(path, file).unwrap_or_else(|error| Some(Refusal::Unreadable.logged(path)(error)));
            refusal.map(|refusal| (path.clone(), (file, refusal)))
        })?;
        let unchanged = earlier.into_iter().flat_map(|earlier| &earlier.external).filter(|(path, _)| !changes.contains_key(*path));
        Ok(unchanged.map(|(path, external)| (path.clone(), *external)).chain(entered.into_iter().flatten()).collect())
    }
}
