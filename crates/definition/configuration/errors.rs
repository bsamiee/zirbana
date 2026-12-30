use core::fmt::Display;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::reference::ProcessReference;

use crate::queries::QueryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum ProjectError {
    #[error("`{}` {reason}", project.display())]
    Refused { project: PathBuf, reason: String },
    #[error("{tool} cannot evaluate `{}`: {reason}", project.display())]
    Unavailable { tool: &'static str, project: PathBuf, reason: String },
    #[error("`{}` cannot be written, as {holder} takes its name", target.display())]
    Taken { target: PathBuf, holder: String },
    #[error("could not access `{}`", path.display())]
    Inaccessible { path: PathBuf, source: Arc<io::Error> },
    #[error(
        "`{}` stays as it was. Its `print` command ran without {}. Secrets have to be set, and connections exist once the services of the app run",
        document.display(), missing.iter().format_with(", ", |name, out| out(&format_args!("`{name}`")))
    )]
    Unprinted { document: PathBuf, missing: BTreeSet<String>, source: Box<Self> },
}

impl ProjectError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Inaccessible { source, .. } => source.kind(),
            Self::Unavailable { .. } => ErrorKind::Other,
            Self::Refused { .. } | Self::Taken { .. } | Self::Unprinted { .. } => ErrorKind::InvalidInput,
        }
    }

    pub(crate) fn within(self, root: &Path) -> Self {
        let path = |path: PathBuf| match path.strip_prefix(root) {
            Ok(inside) if inside.as_os_str().is_empty() => ".".into(),
            Ok(inside) => inside.into(),
            Err(_) => path,
        };
        let text = |text: String| text.replace(&format!("{}/", root.display()), "");
        match self {
            Self::Refused { project, reason } => Self::Refused { project: path(project), reason: text(reason) },
            Self::Unavailable { tool, project, reason } => Self::Unavailable { tool, project: path(project), reason: text(reason) },
            Self::Taken { target, holder } => Self::Taken { target: path(target), holder: text(holder) },
            Self::Inaccessible { path: held, source } => Self::Inaccessible { path: path(held), source },
            Self::Unprinted { document, missing, source } => Self::Unprinted { document: path(document), missing, source: Box::new(source.within(root)) },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    #[error(transparent)]
    Query(#[from] QueryError),
    #[error("the client of `{process}` needs {dependency} among the dependencies of the app")]
    MissingDependency { process: ProcessReference, dependency: String },
    #[error("no client of `{process}` can be generated: {reason}")]
    Stubs { process: ProcessReference, reason: String },
    #[error("`{process}` and `{other}` define what C# generates into `{}` differently. State a `csharp_namespace` of its own in the `.proto` files of one", file.display())]
    Redefined { file: PathBuf, process: ProcessReference, other: ProcessReference },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unwritten(queries: NEVec<QueryError>) -> NEVec<RenderError> { queries.into_nonempty_iter().map(RenderError::from).collect() }

pub(crate) fn refused(project: &Path, reason: impl Display) -> ProjectError { ProjectError::Refused { project: project.into(), reason: reason.to_string() } }

pub(crate) fn inaccessible(path: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Inaccessible { path: path.into(), source: Arc::new(source) } }
