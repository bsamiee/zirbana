use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use zirbana_deployment::DeploymentError;
use zirbana_document::definition::Document;
use zirbana_document::definition::DocumentError;
use zirbana_document::source::Sites;
use zirbana_terminal::process::Group;

use crate::error::{CliError, DefinitionError, Found, Operation};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Language {
    TypeScript,
    Python,
}

struct HostSpec {
    file: &'static str,
    program: &'static str,
    arguments: &'static [&'static str],
    unset: &'static [&'static str],
}

impl Language {
    const fn spec(self) -> HostSpec {
        match self {
            Self::TypeScript => HostSpec {
                file: "backend.ts",
                program: "node",
                arguments: &["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_RUNNER ?? "zirbana/definition")"#],
                unset: &["NODE_OPTIONS"],
            },
            Self::Python => HostSpec { file: "backend.py", program: "python3", arguments: &["-m", "zirbana.definition"], unset: &["PYTHONSAFEPATH", "PYTHONINSPECT"] },
        }
    }

    pub(crate) const fn file(self) -> &'static str { self.spec().file }

    pub(crate) const fn program(self) -> &'static str { self.spec().program }

    pub(crate) async fn detect(directory: &Path) -> Result<Self, CliError> {
        let (typescript, python) = tokio::join!(fs_err::tokio::try_exists(directory.join(Self::TypeScript.file())), fs_err::tokio::try_exists(directory.join(Self::Python.file())),);
        let opening = |source| Operation::Read.failure(source);
        match (typescript.map_err(opening), python.map_err(opening)) {
            (Ok(true), Ok(false)) => Ok(Self::TypeScript),
            (Ok(false), Ok(true)) => Ok(Self::Python),
            (Ok(false), Ok(false)) => Err(DefinitionError::Definitions { found: Found::Neither }.into()),
            (Ok(true), Ok(true)) => Err(DefinitionError::Definitions { found: Found::Both }.into()),
            (Err(first), Err(second)) => Err(CliError::Multiple(Box::new(nonempty_collections::nev![first, second]))),
            (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        }
    }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub(crate) enum Output {
    #[display("its document")]
    Document,
    #[display("its map of records' sites")]
    Sites,
}

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Declaration {
    pub(crate) bytes: Vec<u8>,
    pub(crate) project: zirbana_document::definition::Project,
    sites: Sites,
}

impl Declaration {
    pub(crate) const fn document(&self) -> &Document { self.project.document() }

    pub(crate) fn value(&self) -> Result<serde_json::Value, CliError> {
        zirbana_document::wire::read(&self.bytes).map_err(|source| DefinitionError::Shaped { written: self.sites.shape(&source).cloned(), source }.into())
    }

    pub(crate) fn attach(&self, error: CliError) -> CliError {
        match error {
            CliError::Deployment(DeploymentError::Cleanup { source, cleanup }) =>
                CliError::Cleanup { source: Box::new(self.attach((*source).into())), cleanup: Box::new(self.attach((*cleanup).into())) },
            CliError::Deployment(error) => match error.into_refusals() {
                Ok((environment, refusals)) => {
                    let scope = environment.as_ref().and_then(|name| self.project.environment(name));
                    DefinitionError::Refused(self.sites.refusals(&self.project, scope, refusals)).into()
                }
                Err(error) => error.into(),
            },
            CliError::Multiple(errors) => CliError::Multiple(Box::new((*errors).into_nonempty_iter().map(|failure| self.attach(failure)).collect())),
            other => other,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn evaluate(directory: &Path, path: &OsStr) -> Result<Declaration, CliError> {
    let language = Language::detect(directory).await?;
    let HostSpec { file, program, arguments, unset } = language.spec();
    let opening = |source| CliError::Io { operation: Operation::Read, source };
    fs_err::tokio::File::open(directory.join(file)).await.map_err(opening)?.read(&mut [0]).await.map_err(opening)?;
    let folder = TempDir::with_prefix(concat!(env!("CARGO_BIN_NAME"), "-")).map_err(|source| Operation::Scratch.failure(source))?;
    let launching = |source| CliError::Io { operation: Operation::Start(language), source };
    let mut command = Command::new(program);
    command.current_dir(directory).env("PATH", path).env("ZIRBANA_OUTDIR", folder.path()).args(arguments).arg(file).stdin(Stdio::null()).stdout(io::stderr());
    unset.iter().for_each(|variable| {
        command.env_remove(variable);
    });
    let mut child = Group::spawn(&mut command).map_err(launching)?;
    let status = child.wait().await.map_err(launching)?;
    status.exit_ok().map_err(|source| DefinitionError::Failed { language, source })?;
    let unwritten = |output| {
        move |source: io::Error| match source.kind() {
            ErrorKind::NotFound => DefinitionError::Unwritten { language, output }.into(),
            _ => opening(source),
        }
    };
    let (bytes, map) = tokio::join!(fs_err::tokio::read(folder.path().join("document.json")), fs_err::tokio::read(folder.path().join("written.json")));
    let (bytes, map) = match (bytes.map_err(unwritten(Output::Document)), map.map_err(unwritten(Output::Sites))) {
        (Ok(bytes), Ok(map)) => (bytes, map),
        (Err(first), Err(second)) => return Err(CliError::Multiple(Box::new(nonempty_collections::nev![first, second]))),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => return Err(error),
    };
    let sites = Sites::read(&map).map_err(|source| DefinitionError::Unmapped { language, source })?;
    let project = zirbana_document::definition::Project::from_json(&bytes).map_err(|error| match error {
        DocumentError::Shape(source) => DefinitionError::Shaped { written: sites.shape(&source).cloned(), source },
        DocumentError::Rules { diagnostics, .. } => DefinitionError::Refused(diagnostics.into_nonempty_iter().map(|item| sites.locate(item)).collect()),
    })?;
    Ok(Declaration { bytes, project, sites })
}
