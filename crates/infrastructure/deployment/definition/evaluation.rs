use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use zirbana::diagnostics::SourceMap;
use zirbana::project::{DocumentError, Project};
use zirbana_terminal::process::Group;

use super::languages::{Language, Runtime};
use super::{Definition, DefinitionError, DefinitionOutput};
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn evaluate(folder: &Path, path: &OsStr) -> Result<Definition, DeploymentError> {
    let language = Language::detect(folder).await?;
    let Runtime { file, program, arguments, unset } = language.runtime();
    fs_err::tokio::File::open(folder.join(file)).await.map_err(DefinitionError::Read)?.read(&mut [0]).await.map_err(DefinitionError::Read)?;
    let output = TempDir::new().map_err(DefinitionError::Workspace)?;
    let mut command = Command::new(program);
    command.current_dir(folder).env("PATH", path).args(arguments).arg(output.path()).arg(file).stdin(Stdio::null()).stdout(io::stderr());
    unset.iter().for_each(|variable| {
        command.env_remove(variable);
    });
    let start = |source| DefinitionError::Start { language, source };
    let status = Group::spawn(&mut command).map_err(start)?.wait().await.map_err(start)?;
    status.exit_ok().map_err(|source| DefinitionError::Failed { language, source })?;
    let read = async |name: &str, kind: DefinitionOutput| {
        fs_err::tokio::read(output.path().join(name)).await.map_err(|source| match source.kind() {
            ErrorKind::NotFound => DeploymentError::from(DefinitionError::Unwritten { language, output: kind }),
            _ => DefinitionError::Read(source).into(),
        })
    };
    let (bytes, positions) = match tokio::join!(read("document.json", DefinitionOutput::Document), read("positions.json", DefinitionOutput::Positions)) {
        (Ok(bytes), Ok(positions)) => Ok((bytes, positions)),
        (Err(first), Err(second)) => Err(DeploymentError::Observations(nonempty_collections::nev![first, second])),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
    }?;
    let source = SourceMap::read(&positions).map_err(|failure| DefinitionError::Positions { language, source: failure })?;
    let project = Project::from_json(&bytes).map_err(|error| match error {
        DocumentError::Shape(failure) => DefinitionError::Malformed { position: source.shape(&failure).cloned(), source: failure },
        DocumentError::Rules { diagnostics, .. } => DefinitionError::Refused(diagnostics.into_nonempty_iter().map(|item| source.locate(item)).collect()),
    })?;
    Ok(Definition { bytes, project, source })
}
