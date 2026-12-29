use std::collections::BTreeMap;
use std::io::{self, Read};

use gix::bstr::BString;
use gix::object::tree::EntryKind;
use gix::prelude::Write;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use serde::{Deserialize, Serialize};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::TempDir;
use zirbana_filesystem::existing;

use crate::source::snapshot::{Store, options, populate};
use crate::source::{Snapshot, SourceError, Unavailable, WorkingTree, blocking, entries, path_from_bytes, permissions};

// --- [VALUES] --------------------------------------------------------------------------

const REFUSALS: &str = "source-refusals.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedTree {
    tree: String,
    refused: Vec<(Vec<u8>, Unavailable)>,
}

impl ArchivedTree {
    #[must_use]
    pub fn tree(&self) -> &str { &self.tree }

    pub async fn materialize(&self, bytes: Vec<u8>) -> Result<TempDir, SourceError> {
        let expected = ObjectId::from_hex(self.tree.as_bytes()).map_err(io::Error::other)?;
        let mut refused = self.refused.clone();
        blocking(move || {
            let view = tempfile::tempdir()?;
            let creation = gix::create::Options { object_hash: Some(expected.kind()), ..gix::create::Options::default() };
            let git = ThreadSafeRepository::init_opts(view.path(), gix::create::Kind::WithWorktree, creation, options())?;
            let repository = git.to_thread_local();
            let found = restore(&repository, &mut Archive::new(bytes.as_slice()), expected)?;
            let mut index = repository.index_from_tree(&found)?;
            let permissions = repository.objects.shared_repository_permissions;
            refused.extend(populate(&repository, &mut index, view.path())?.map(|(path, reason)| (path.into(), reason)));
            index.write(gix::index::write::Options::default(), permissions)?;
            fs_err::write(repository.git_dir().join(REFUSALS), serde_json::to_vec(&refused).map_err(io::Error::other)?)?;
            Ok(view)
        })
        .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHECKOUTS]

impl WorkingTree {
    pub async fn archive(&self) -> Result<(ArchivedTree, Vec<u8>), SourceError> {
        let refused = self.refusals.iter().map(|(path, failure)| (path.to_vec(), failure.clone())).collect();
        self.source
            .open(move |repository, tree| {
                let mut archive = Builder::new(Vec::new());
                pack(&repository, tree, &mut archive)?;
                Ok((ArchivedTree { tree: tree.to_string(), refused }, archive.into_inner()?))
            })
            .await
    }
}

pub(super) fn refusals(repository: &Repository) -> Result<BTreeMap<BString, Unavailable>, SourceError> {
    let recorded = existing(fs_err::read(repository.git_dir().join(REFUSALS)))?;
    let decode = |bytes: &[u8]| serde_path_to_error::deserialize::<_, Vec<(Vec<u8>, Unavailable)>>(&mut serde_json::Deserializer::from_slice(bytes));
    let refused = recorded.as_deref().map(decode).transpose().map_err(io::Error::other)?;
    Ok(refused.into_iter().flatten().map(|(path, failure)| (path.into(), failure)).collect())
}

// --- [LAYERS]

impl Snapshot {
    pub(crate) fn pack(&self, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> { pack(&self.store.repository(), self.tree, layer) }

    pub(crate) fn unpack(files: &mut Archive<impl Read>, expected: ObjectId) -> Result<Self, SourceError> {
        let store = Store::create(expected.kind())?;
        Ok(Self { tree: restore(&store.repository(), files, expected)?, store })
    }
}

fn pack(repository: &Repository, tree: ObjectId, layer: &mut Builder<impl io::Write>) -> Result<(), SourceError> {
    let mut files = entries(repository, tree)?.into_iter().filter(|entry| entry.mode.is_no_tree());
    files.try_for_each(|Entry { mode, filepath, oid }| {
        let mut header = Header::new_gnu();
        let bytes = repository.find_blob(oid)?.take_data();
        let content = match mode.kind() {
            EntryKind::Link => {
                header.set_entry_type(EntryType::Symlink);
                header.set_mode(0o777);
                layer.append_pax_extensions([("linkpath", bytes.as_slice())])?;
                [].as_slice()
            }
            kind => {
                header.set_mode(permissions(kind));
                bytes.as_slice()
            }
        };
        header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
        Ok(layer.append_data(&mut header, path_from_bytes(&filepath), content)?)
    })
}

fn restore(repository: &Repository, files: &mut Archive<impl Read>, expected: ObjectId) -> Result<ObjectId, SourceError> {
    let mut editor = repository.edit_tree(ObjectId::empty_tree(expected.kind()))?;
    files.entries()?.try_for_each(|entry| {
        let mut entry = entry?;
        let path = BString::from(entry.path_bytes().into_owned());
        let (kind, object) = match entry.header().entry_type() {
            EntryType::Symlink => (EntryKind::Link, repository.write_blob(entry.link_name_bytes().unwrap_or_default())?.detach()),
            _ => {
                let kind = match entry.header().mode()? & 0o100 {
                    0 => EntryKind::Blob,
                    _ => EntryKind::BlobExecutable,
                };
                (kind, repository.objects.write_stream(gix::objs::Kind::Blob, entry.size(), &mut entry)?)
            }
        };
        editor.upsert(path, kind, object).map(drop).map_err(SourceError::from)
    })?;
    let found = editor.write()?.detach();
    (found == expected).then_some(found).ok_or(SourceError::Changed { expected, found })
}
