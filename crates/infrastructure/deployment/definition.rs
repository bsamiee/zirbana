use core::fmt;
use core::future::pending;
use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use futures::{StreamExt, future::join, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use tempfile::TempDir;
use tokio::io::stderr;
use tokio::process::Command;
use tokio_util::io::InspectWriter;
use zirbana::diagnostics::{Diagnostic, SourceMap, SourcePosition};
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project};
use zirbana::reference::Segment;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{ExitStatus, Group};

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

    pub(crate) const fn source(&self) -> &SourceMap { &self.source }

    #[must_use]
    pub fn with_source(&self, error: DeploymentError) -> DeploymentError { self.with_source_in(error, None) }

    pub(crate) fn with_source_in(&self, error: DeploymentError, environment: Option<&Name>) -> DeploymentError { locate_error(error, self.document(), &self.source, environment) }
}

pub(crate) fn locate_error(error: DeploymentError, document: &Document, positions: &SourceMap, within: Option<&Name>) -> DeploymentError {
    let located = |failure| locate_error(failure, document, positions, within);
    match error {
        DeploymentError::Cleanup { failure, cleanup } => located(*failure).cleanup(located(*cleanup)),
        DeploymentError::Failed(errors) => DeploymentError::Failed(errors.into_nonempty_iter().map(located).collect()),
        DeploymentError::At { subject, source } => {
            let scope = match &subject {
                Subject::Declared(address) if let [Segment::Environment(name)] = address.segments() => Some(name),
                _ => within,
            };
            locate_error(*source, document, positions, scope).at(subject)
        }
        DeploymentError::During { operation, source } => located(*source).during(operation),
        DeploymentError::QueryFiles { app, resource, directory, source } => DeploymentError::QueryFiles { app, resource, directory, source: Box::new(located(*source)) },
        DeploymentError::PartialPlan(mut plan) => {
            let environment = &plan.environment;
            let failures = match &mut plan.scope {
                crate::report::Scope::Local { failures, .. } => failures,
                crate::report::Scope::Named { inventory, .. } => &mut inventory.failures,
            };
            *failures = core::mem::take(failures).into_iter().map(|failure| locate_error(failure, document, positions, Some(environment))).collect();
            DeploymentError::PartialPlan(plan)
        }
        DeploymentError::Refused { refusals, environment } => {
            let scope = environment.as_ref().or(within).and_then(|name| document.environment(name));
            DefinitionError::Refused(positions.locate(document, scope, refusals)).into()
        }
        other => other,
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DefinitionError {
    #[error("no definition (`{}` or `{}`) was found for this directory", Language::TypeScript.file(), Language::Python.file())]
    Missing,
    #[error("`{}` holds both `{}` and `{}`. Keep the definition in one file", .0.display(), Language::TypeScript.file(), Language::Python.file())]
    Ambiguous(PathBuf),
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
    pub fn diagnostics(&self) -> Vec<crate::requests::Diagnostic> {
        match self {
            Self::Malformed { source, position } => vec![crate::requests::Diagnostic { message: source.to_string(), position: position.as_ref().map(Into::into), related: Vec::new() }],
            Self::Refused(diagnostics) => diagnostics.iter().map(Into::into).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lower")]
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

    pub async fn project_root(directory: &Path) -> Result<PathBuf, DeploymentError> {
        let (root, language) = Self::project_at(directory).await?;
        language.map(|_| root).ok_or_else(|| DefinitionError::Missing.into())
    }

    pub async fn project_at(directory: &Path) -> Result<(PathBuf, Option<Self>), DeploymentError> {
        let directory = fs_err::tokio::canonicalize(directory).await.map_err(|source| DeploymentError::from(source).during("resolve the project directory"))?;
        let projects =
            stream::iter(directory.ancestors()).filter_map(async |folder| Self::in_directory(folder).await.map(|language| language.map(|language| (folder.to_owned(), Some(language)))).transpose());
        let found = Box::pin(projects).next().await.transpose()?;
        Ok(found.unwrap_or((directory, None)))
    }

    pub(super) async fn in_directory(folder: &Path) -> Result<Option<Self>, DeploymentError> {
        let present = async |language: Self| {
            let file = zirbana_filesystem::existing(fs_err::tokio::metadata(folder.join(language.file())).await).map_err(unread)?;
            Ok::<_, DeploymentError>(file.is_some_and(|file| file.is_file()))
        };
        let (typescript, python) = join(present(Self::TypeScript), present(Self::Python)).await;
        match both(typescript, python)? {
            (true, false) => Ok(Some(Self::TypeScript)),
            (false, true) => Ok(Some(Self::Python)),
            (false, false) => Ok(None),
            (true, true) => Err(DefinitionError::Ambiguous(folder.to_owned()).into()),
        }
    }

    pub(crate) async fn detect(folder: &Path) -> Result<Self, DeploymentError> { Self::in_directory(folder).await?.ok_or_else(|| DefinitionError::Missing.into()) }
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
    let running = Group::capture(&mut command, None, shown, Duration::ZERO, pending::<!>()).await;
    let Ok(ended) = running.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source).during("evaluate the definition"))?;
    match ended {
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
