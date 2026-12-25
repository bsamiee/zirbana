use core::fmt;
use core::future::pending;
use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use tempfile::TempDir;
use tokio::io::stderr;
use tokio::process::Command;
use tokio_util::io::InspectWriter;
use zirbana::diagnostics::{Diagnostic, SourceMap, SourcePosition};
use zirbana::project::{Document, DocumentError, Project};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{ExitStatus, Group, Output};

use crate::errors::both;
use crate::host::{Host, Run};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod packages;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Definition {
    bytes: Vec<u8>,
    project: Project,
    source: SourceMap,
}

impl Definition {
    pub async fn load(run: &Run, host: &Host) -> Result<Self, DeploymentError> { run.bounded(async || evaluate(&host.root, &host.path).await).await }

    #[must_use]
    pub const fn document(&self) -> &Document { self.project.document() }

    #[must_use]
    pub fn into_document(self) -> Document { self.project.into_document() }

    #[must_use]
    pub fn bytes(&self) -> &[u8] { &self.bytes }

    pub fn value(&self) -> Result<serde_json::Value, DeploymentError> { Ok(zirbana::decoding::read(&self.bytes)?) }

    #[must_use]
    pub fn with_source(&self, error: DeploymentError) -> DeploymentError {
        match error {
            DeploymentError::Cleanup { failure, cleanup } => self.with_source(*failure).cleanup(self.with_source(*cleanup)),
            DeploymentError::Failed(errors) => DeploymentError::Failed(errors.into_nonempty_iter().map(|failure| self.with_source(failure)).collect()),
            DeploymentError::At { subject, source } => self.with_source(*source).at(subject),
            DeploymentError::During { operation, source } => self.with_source(*source).during(operation),
            DeploymentError::Refused { refusals, environment } => {
                let scope = environment.as_ref().and_then(|name| self.document().environment(name));
                DefinitionError::Refused(self.source.locate(self.document(), scope, refusals)).into()
            }
            other => other,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error("this directory holds no definition, `{}` or `{}`", Language::TypeScript.file(), Language::Python.file())]
    Missing,
    #[error("this directory holds both `{}` and `{}`, where a definition is one file", Language::TypeScript.file(), Language::Python.file())]
    Ambiguous,
    #[error("definition `{}` failed: `{}` {status}", language.file(), language.runtime().program)]
    Failed { language: Language, status: ExitStatus, stderr: String },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: &'static str },
    #[error("definition `{}` wrote a map of source positions this engine cannot read", language.file())]
    Positions { language: Language, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("the definition printed a document this engine refuses{}", written(position.as_ref()))]
    Malformed { source: serde_path_to_error::Error<serde_json::Error>, position: Option<SourcePosition> },
    #[error("{}", _0.iter().format_with("\n", |located, line| line(&diagnostic(located))))]
    Refused(NEVec<Diagnostic>),
}

impl DefinitionError {
    #[must_use]
    pub fn positions(&self) -> Vec<(&SourcePosition, bool)> {
        match self {
            Self::Malformed { position, .. } => position.iter().map(|position| (position, false)).collect(),
            Self::Refused(diagnostics) =>
                diagnostics.iter().flat_map(|located| located.position.iter().map(|position| (position, false)).chain(located.related.iter().map(|position| (position, true)))).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    Python,
}

struct Runtime {
    file: &'static str,
    program: &'static str,
    arguments: &'static [&'static str],
    unset: &'static [&'static str],
}

impl Language {
    const fn runtime(self) -> Runtime {
        match self {
            Self::TypeScript => Runtime {
                file: "backend.ts",
                program: "node",
                arguments: &["--input-type=module", "--eval", r#"await import(process.env.ZIRBANA_EVALUATOR ?? "zirbana/evaluation")"#],
                unset: &["NODE_OPTIONS"],
            },
            Self::Python => Runtime { file: "backend.py", program: "python3", arguments: &["-m", "zirbana.evaluation"], unset: &["PYTHONSAFEPATH", "PYTHONINSPECT"] },
        }
    }

    #[must_use]
    pub const fn file(self) -> &'static str { self.runtime().file }

    async fn detect(folder: &Path) -> Result<Self, DeploymentError> {
        let present = async |language: Self| fs_err::tokio::try_exists(folder.join(language.file())).await.map_err(unread);
        let (typescript, python) = tokio::join!(present(Self::TypeScript), present(Self::Python));
        match both(typescript, python)? {
            (true, false) => Ok(Self::TypeScript),
            (false, true) => Ok(Self::Python),
            (false, false) => Err(DefinitionError::Missing.into()),
            (true, true) => Err(DefinitionError::Ambiguous.into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unread(source: io::Error) -> DeploymentError { DeploymentError::from(source).during("read the definition") }

async fn evaluate(folder: &Path, path: &OsStr) -> Result<Definition, DeploymentError> {
    let language = Language::detect(folder).await?;
    let Runtime { file, program, arguments, unset } = language.runtime();
    let output = TempDir::new().map_err(|source| DeploymentError::from(source).during("create a folder for the definition's output"))?;
    let mut command = Command::new(program);
    command.current_dir(folder).env("PATH", path).args(arguments).arg(output.path()).arg(file);
    unset.iter().for_each(|variable| {
        command.env_remove(variable);
    });
    let mut faults = Capture::default();
    let shown = (stderr(), InspectWriter::new(stderr(), |bytes| faults.push(bytes)));
    let ended = Group::capture(&mut command, None, shown, Duration::from_secs(1), pending::<!>()).await;
    let ended = ended.and_then(|Output { status, wait_error, .. }| status.ok_or_else(|| wait_error.unwrap_or_else(|| ErrorKind::TimedOut.into())));
    match ended.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source).during("evaluate the definition"))? {
        ExitStatus::Exited(0) => (),
        status => return Err(DefinitionError::Failed { language, status, stderr: String::from_utf8_lossy(&Vec::<u8>::from(faults.finish())).into_owned() }.into()),
    }
    let read = async |name: &str, described: &'static str| {
        fs_err::tokio::read(output.path().join(name)).await.map_err(|source| match source.kind() {
            ErrorKind::NotFound => DeploymentError::from(DefinitionError::Unwritten { language, output: described }),
            _ => unread(source),
        })
    };
    let (bytes, positions) = tokio::join!(read("document.json", "its document"), read("positions.json", "its map of source positions"));
    let (bytes, positions) = both(bytes, positions)?;
    let source = SourceMap::read(&positions).map_err(|failure| DefinitionError::Positions { language, source: failure })?;
    let project = Project::from_json(&bytes).map_err(|error| match error {
        DocumentError::Shape(failure) => DefinitionError::Malformed { position: source.shape(&failure).cloned(), source: failure },
        DocumentError::Rules { document, refusals } => DefinitionError::Refused(source.locate(&document, None, refusals)),
    })?;
    Ok(Definition { bytes, project, source })
}

fn written(position: Option<&SourcePosition>) -> impl fmt::Display {
    fmt::from_fn(move |out| position.map_or(Ok(()), |SourcePosition(file, line)| write!(out, ", written at {}:{line}", file.display())))
}

fn diagnostic(located: &Diagnostic) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "the definition printed a document this engine refuses{}: {}", written(located.position.as_ref()), located.refusal)?;
        located.related.iter().try_for_each(|SourcePosition(file, line)| write!(out, "\n  related: {}:{line}", file.display()))
    })
}
