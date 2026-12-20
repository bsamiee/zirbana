use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::{self, Path, PathBuf};
use std::process::Command;

use zirbana_codegen::application::project;
use zirbana_codegen::error::CodegenError;
use zirbana_document::names::Name;

use super::present;
use crate::error::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn pyproject(folder: &Path, app: &Name) -> Result<Option<PathBuf>, DeploymentError> {
    present(folder.join(project::PYPROJECT))?
        .map(|(_, text)| {
            let packages = project::packages(folder, &text).map_err(|source| DeploymentError::Resources { app: app.clone(), source })?;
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

pub(super) fn dotnet(project: &Path, app: &Name) -> Result<Option<(PathBuf, String)>, DeploymentError> {
    let present = project::csharp(project).map(|placed| fs_err::exists(project).map(|exists| exists.then_some(placed))).transpose()?.flatten();
    let refused = |source| DeploymentError::Resources { app: app.clone(), source };
    present.map(|(file, fallback)| {
        let entered = path::absolute(project)?;
        let mut build = Command::new("dotnet");
        entered.parent().into_iter().for_each(|folder| { build.current_dir(folder); });
        let result = build.arg("msbuild").arg(entered).args(["-nologo", "-verbosity:quiet", "-getProperty:RootNamespace"]).output();
        let namespace = match result {
            Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(fallback),
            Err(error) => Err(DeploymentError::from(error)),
            Ok(printed) if printed.status.success() => String::from_utf8(printed.stdout)
                .map(|value| project::namespace(value.trim()))
                .map_err(|source| refused(CodegenError::Namespace { project: project.to_owned(), source })),
            Ok(printed) => {
                let diagnostic = [printed.stdout, printed.stderr].iter().map(|bytes| String::from_utf8_lossy(bytes)).collect::<Vec<_>>().join("\n");
                Err(refused(CodegenError::Msbuild { project: project.to_owned(), status: printed.status, diagnostic }))
            }
        }?;
        Ok((file, namespace))
    }).transpose()
}
