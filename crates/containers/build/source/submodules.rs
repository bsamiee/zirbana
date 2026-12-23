use std::collections::BTreeMap;
use std::path::PathBuf;

use gix::Repository;
use gix::bstr::{BString, ByteSlice};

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
            found.insert(path.clone(), checkout.git_dir().to_owned());
            pending.push((path, checkout));
        }
    }
    Ok(found)
}
