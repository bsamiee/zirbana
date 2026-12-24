use std::collections::BTreeMap;
use std::path::PathBuf;

use gix::bstr::{BString, ByteSlice};
use gix::object::tree::EntryKind;
use gix::{ObjectId, Repository};

use crate::source::SourceError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn declared(repository: &Repository) -> Result<BTreeMap<BString, gix::Submodule<'_>>, gix::Error> {
    repository.submodules()?.into_iter().flatten().map(|module| Ok((module.path()?, module))).collect()
}

pub(super) fn checkouts(repository: &Repository) -> Result<BTreeMap<BString, PathBuf>, SourceError> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(BString::default(), repository.clone())];
    while let Some((folder, held)) = pending.pop() {
        for (path, module) in declared(&held)? {
            let Some(checkout) = module.open()? else { continue };
            let path = if folder.is_empty() { path } else { BString::from([folder.as_bytes(), b"/", path.as_bytes()].concat()) };
            found.insert(path.clone(), checkout.common_dir().to_owned());
            pending.push((path, checkout));
        }
    }
    Ok(found)
}

pub(super) fn embed(repository: &Repository, tree: ObjectId, path: &BString) -> Result<ObjectId, SourceError> {
    let linked = repository.find_tree(tree)?.lookup_entry(path.split_str("/"))?.filter(|entry| entry.mode().is_commit());
    let commit = linked.map(|entry| repository.try_find_object(entry.object_id())).transpose()?.flatten();
    commit.map_or(Ok(tree), |commit| Ok(repository.edit_tree(tree)?.upsert(path, EntryKind::Tree, commit.peel_to_tree()?.id)?.write()?.detach()))
}
