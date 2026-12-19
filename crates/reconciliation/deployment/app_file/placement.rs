use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::{self, Path, PathBuf};

use zirbana_codegen::typescript::{Config, Extends};
use zirbana_codegen::{python, typescript};
use zirbana_document::Name;

use super::present;
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn node(folder: &Path, app: &Name) -> Result<PathBuf, DeploymentError> {
    fn followed(extends: &Extends, manifests: &mut BTreeMap<PathBuf, String>, seen: &mut BTreeSet<PathBuf>) -> io::Result<Option<(PathBuf, String)>> {
        let read = extends.manifests().filter(|manifest| !manifests.contains_key(manifest)).map(present).collect::<io::Result<Vec<_>>>()?;
        manifests.extend(read.into_iter().flatten());
        let candidates = extends.candidates(manifests);
        let reached = candidates.into_iter().map(present).find_map(Result::transpose).transpose()?;
        Ok(reached.filter(|(path, _)| seen.insert(path.clone())))
    }
    let refused = |source| DeploymentError::Resources { app: app.clone(), source };
    let within = path::absolute(folder)?;
    let names = fs_err::read_dir(&within)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    let mut pending = Config::projects(&within, names).map(|at| fs_err::read_to_string(&at).map(|text| (at, text))).collect::<io::Result<Vec<_>>>()?;
    let mut seen = pending.iter().map(|(at, _)| at.clone()).collect::<BTreeSet<_>>();
    let mut manifests = BTreeMap::new();
    let configs = iter::from_fn(|| {
        pending.pop().map(|(at, text)| {
            let config = Config::read(at.clone(), &text).map_err(refused)?;
            let reached = config.extended().map(|extends| followed(extends, &mut manifests, &mut seen));
            pending.extend(reached.collect::<io::Result<Vec<_>>>()?.into_iter().flatten());
            Ok((at, config))
        })
    })
    .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let file = typescript::path(&within, &configs, &manifests).map_err(refused)?;
    Ok(file.strip_prefix(&within).map_or_else(|_| file.clone(), |relative| folder.join(relative)))
}
pub(super) fn pyproject(folder: &Path, app: &Name) -> Result<Option<PathBuf>, DeploymentError> {
    present(folder.join(python::CONFIG))?
        .map(|(_, text)| {
            let packages = python::packages(folder, &text).map_err(|source| DeploymentError::Resources { app: app.clone(), source })?;
            let held = packages.markers().map(|marker| match fs_err::metadata(&marker) {
                Ok(metadata) => Ok(metadata.is_file().then_some(marker)),
                Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
                Err(unread) => Err(unread),
            });
            let held = held.filter_map(Result::transpose).collect::<io::Result<BTreeSet<_>>>()?;
            Ok(packages.path(&held))
        })
        .transpose()
}
