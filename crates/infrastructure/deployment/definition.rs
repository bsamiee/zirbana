use core::fmt;
use std::io;
use std::process::ExitStatusError;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::diagnostics::{Diagnostic, SourceMap, SourcePosition};
use zirbana::project::{Document, Project};
use zirbana::quantities::Duration;

use self::evaluation::evaluate;
use self::languages::Language;
use crate::DeploymentError;
use crate::host::{Host, Run};

pub(crate) mod evaluation;
pub(crate) mod languages;
pub(crate) mod packages;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Definition {
    bytes: Vec<u8>,
    project: Project,
    source: SourceMap,
}

impl Definition {
    pub async fn load(run: &mut Run, host: &Host, within: Option<Duration>) -> Result<Self, DeploymentError> {
        run.bound(within);
        let definition = run.bounded(async || evaluate(&host.root, &host.path).await).await?;
        run.bound(within.into_iter().chain(definition.document().timeout).min());
        Ok(definition)
    }

    #[must_use]
    pub const fn document(&self) -> &Document { self.project.document() }

    #[must_use]
    pub fn into_document(self) -> Document { self.project.into_document() }

    #[must_use]
    pub fn bytes(&self) -> &[u8] { &self.bytes }

    pub fn value(&self) -> Result<serde_json::Value, DeploymentError> {
        zirbana::decoding::read(&self.bytes).map_err(|source| DefinitionError::Malformed { position: self.source.shape(&source).cloned(), source }.into())
    }

    #[must_use]
    pub fn with_source(&self, error: DeploymentError) -> DeploymentError {
        match error {
            DeploymentError::Cleanup { source, cleanup } => DeploymentError::Cleanup { source: Box::new(self.with_source(*source)), cleanup: Box::new(self.with_source(*cleanup)) },
            DeploymentError::Failed(errors) => DeploymentError::Failed(errors.into_nonempty_iter().map(|failure| self.with_source(failure)).collect()),
            DeploymentError::At { subject, source } => DeploymentError::At { subject, source: Box::new(self.with_source(*source)) },
            DeploymentError::Refused { refusals, environment } => {
                let scope = environment.as_ref().and_then(|name| self.document().environment(name));
                DefinitionError::Refused(self.source.locate(self.document(), scope, refusals)).into()
            }
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum DefinitionOutput {
    #[display("its document")]
    Document,
    #[display("its map of source positions")]
    Positions,
}

#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error("this directory holds no definition, `{}` or `{}`", Language::TypeScript.file(), Language::Python.file())]
    Missing,
    #[error("this directory holds both `{}` and `{}`, where a definition is one file", Language::TypeScript.file(), Language::Python.file())]
    Ambiguous,
    #[error("could not read the definition")]
    Read(#[source] io::Error),
    #[error("could not create a folder for the definition's output")]
    Workspace(#[source] io::Error),
    #[error("could not start {}", language.program())]
    Start { language: Language, source: io::Error },
    #[error("definition `{}` failed", language.file())]
    Failed { language: Language, source: ExitStatusError },
    #[error("definition `{}` ended before {output} was written", language.file())]
    Unwritten { language: Language, output: DefinitionOutput },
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn written(position: Option<&SourcePosition>) -> impl fmt::Display {
    fmt::from_fn(move |out| position.map_or(Ok(()), |SourcePosition(file, line)| write!(out, ", written at {}:{line}", file.display())))
}

fn diagnostic(located: &Diagnostic) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "the definition printed a document this engine refuses{}: {}", written(located.position.as_ref()), located.refusal)?;
        located.related.iter().try_for_each(|SourcePosition(file, line)| write!(out, "\n  related: {}:{line}", file.display()))
    })
}
