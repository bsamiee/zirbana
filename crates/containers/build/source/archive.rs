use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use gix::object::tree::EntryKind;
use gix::prelude::Write;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository};
use serde::{Deserialize, Serialize};
use serde_with::{Bytes, DisplayFromStr, FromInto, serde_as};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::TempDir;
use zirbana_filesystem::existing;

use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::{File, Snapshot, Store, blocking, edit_tree, entries, initialize, path_from_bytes, permissions, populate};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD: &str = "archived-tree.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(derive_more::Debug, Serialize, Deserialize)]
pub struct ArchivedTree {
    #[serde_as(as = "DisplayFromStr")]
    tree: ObjectId,
    #[serde_as(as = "Vec<(FromInto<OsString>, _)>")]
    refusals: BTreeMap<PathBuf, Refusal>,
    #[debug(skip)]
    #[serde_as(as = "Bytes")]
    files: Vec<u8>,
}

impl ArchivedTree {
    pub(super) async fn new(source: &Snapshot, refusals: BTreeMap<PathBuf, Refusal>) -> Result<Self, SourceError> {
        let packing = source.open(move |repository, tree| {
            let mut files = Builder::new(Vec::new());
            pack(&repository, tree, &mut files)?;
            Ok(Self { tree, refusals, files: files.into_inner()? })
        });
        packing.await
    }

    pub async fn materialize(self) -> Result<TempDir, SourceError> {
        let Self { tree, mut refusals, files } = self;
        let writing = blocking(move || {
            let folder = tempfile::tempdir()?;
            let repository = initialize(folder.path(), gix::create::Kind::WithWorktree, tree.kind())?.to_thread_local();
            let files = restore(&repository, &mut Archive::new(files.as_slice()), tree)?;
            let (index, unwritten) = populate(&repository, &files, folder.path())?;
            refusals.extend(unwritten);
            gix::index::File::from_state(index, repository.index_path()).write(gix::index::write::Options::default(), repository.objects.shared_repository_permissions)?;
            fs_err::write(repository.git_dir().join(RECORD), serde_json::to_vec(&Self { tree, refusals, files: Vec::new() }).map_err(io::Error::other)?)?;
            Ok(folder)
        });
        writing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn recorded_refusals(git_dir: &Path) -> Result<BTreeMap<PathBuf, Refusal>, SourceError> {
    let record = existing(fs_err::read(git_dir.join(RECORD)))?;
    let decode = |bytes: &[u8]| serde_path_to_error::deserialize::<_, ArchivedTree>(&mut serde_json::Deserializer::from_slice(bytes));
    Ok(record.as_deref().map(decode).transpose().map_err(io::Error::other)?.map_or_default(|archive| archive.refusals))
}

impl Snapshot {
    pub(crate) fn pack(&self, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> { pack(&self.store.repository(), self.tree, layer) }

    pub(crate) fn unpack(files: &mut Archive<impl Read>, expected: ObjectId) -> Result<Self, SourceError> {
        let store = Store::create(expected.kind())?;
        restore(&store.repository(), files, expected)?;
        Ok(Self { tree: expected, store })
    }
}

fn pack(repository: &Repository, tree: ObjectId, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> {
    let files = entries(repository, tree)?;
    files.iter().filter(|entry| entry.mode.is_no_tree()).try_for_each(|entry| append(repository, path_from_bytes(&entry.filepath), entry, layer))
}

pub(crate) fn append(repository: &Repository, path: &Path, Entry { mode, oid, .. }: &Entry, archive: &mut Builder<impl io::Write>) -> Result<(), SourceError> {
    let mut header = Header::new_gnu();
    header.set_mtime(modified(*oid));
    let content = match mode.kind() {
        EntryKind::Tree | EntryKind::Commit => {
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            Vec::new()
        }
        EntryKind::Link => {
            header.set_entry_type(EntryType::Symlink);
            header.set_mode(0o777);
            archive.append_pax_extensions([("linkpath", repository.find_blob(*oid)?.data.as_slice())])?;
            Vec::new()
        }
        kind @ (EntryKind::Blob | EntryKind::BlobExecutable) => {
            header.set_mode(permissions(kind));
            repository.find_blob(*oid)?.take_data()
        }
    };
    header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
    Ok(archive.append_data(&mut header, path, content.as_slice())?)
}

fn modified(content: ObjectId) -> u64 {
    const RECENT: u64 = 1 << 29;
    content.as_slice().first_chunk().map_or(RECENT, |bytes| u64::from(u32::from_be_bytes(*bytes) >> 4) | RECENT)
}

fn restore(repository: &Repository, archive: &mut Archive<impl Read>, expected: ObjectId) -> Result<BTreeMap<PathBuf, File>, SourceError> {
    let files = archive.entries()?.map(|entry| {
        let mut entry = entry?;
        let path = PathBuf::from(entry.path()?);
        let (kind, id) = match entry.header().entry_type() {
            EntryType::Symlink => (EntryKind::Link, repository.write_blob(entry.link_name_bytes().unwrap_or_default())?.detach()),
            _ => {
                let kind = match entry.header().mode()? & 0o100 {
                    0 => EntryKind::Blob,
                    _ => EntryKind::BlobExecutable,
                };
                (kind, repository.objects.write_stream(gix::objs::Kind::Blob, entry.size(), &mut entry)?)
            }
        };
        Ok::<_, SourceError>((path, File { kind, id }))
    });
    let files = files.collect::<Result<BTreeMap<_, _>, _>>()?;
    let found = edit_tree(repository, ObjectId::empty_tree(expected.kind()), files.iter().map(|(path, file)| (path, Some(*file))))?;
    (found == expected).then_some(files).ok_or(SourceError::Changed { expected, found })
}
