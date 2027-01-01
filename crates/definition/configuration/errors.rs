use core::fmt::Display;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::task::spawn_blocking;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference};

use crate::queries::{Place, SqlFile, remedy};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{}` {reason}", path.display())]
pub struct ProjectError {
    pub app: Option<Name>,
    pub path: PathBuf,
    pub kind: ErrorKind,
    pub reason: String,
}

impl ProjectError {
    pub(crate) fn new(path: &Path, kind: ErrorKind, reason: impl Display) -> Self { Self { app: None, path: path.into(), kind, reason: reason.to_string() } }

    pub(crate) fn of(self, app: &Name) -> Self { Self { app: Some(app.clone()), ..self } }

    pub(crate) fn within(self, root: &Path) -> Self {
        let path = match self.path.strip_prefix(root) {
            Ok(inside) if inside.as_os_str().is_empty() => ".".into(),
            Ok(inside) => inside.into(),
            Err(_) => self.path,
        };
        Self { path, reason: self.reason.replace(&format!("{}/", root.display()), ""), ..self }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", _0.iter().format("\n"))]
pub struct WriteError(pub NEVec<ProjectError>);

impl From<ProjectError> for WriteError {
    fn from(error: ProjectError) -> Self { Self(NEVec::new(error)) }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", _0.iter().format_with("\n", |(subject, error), format| format(&format_args!("{subject}: {error}"))))]
pub struct RenderErrors(pub NEVec<(Address, RenderError)>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    #[error("{file} returns more than one column named `{column}`. Give each a name of its own with `AS`")]
    RepeatedColumn { file: SqlFile, column: String },
    #[error("`{}.sql` and `{}.sql` of `{resource}` both become `{name}`. Rename one of the two files", .queries[0], .queries[1])]
    RepeatedName { resource: String, queries: [String; 2], name: String },
    #[error("{file} {place} of type `{data_type}`, {}", remedy(.features))]
    UnsupportedType { file: SqlFile, place: Place, data_type: String, features: Vec<&'static str> },
    #[error("SQL queries need `sqlx` with its feature `postgres` among the dependencies of the app, neither optional nor renamed")]
    MissingDriver,
    #[error("the client of `{process}` needs {dependency} among the dependencies of the app")]
    MissingDependency { process: ProcessReference, dependency: String },
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error("no client of `{process}` can be generated: {reason}")]
    Stubs { process: ProcessReference, reason: String },
    #[error("`{process}` and `{other}` define what C# generates into `{}` differently. State a `csharp_namespace` of its own in the `.proto` files of one", file.display())]
    Redefined { file: PathBuf, process: ProcessReference, other: ProcessReference },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(path: &Path, reason: impl Display) -> ProjectError { ProjectError::new(path, ErrorKind::InvalidInput, reason) }
pub(crate) fn taken(path: &Path, holder: impl Display) -> ProjectError { refused(path, format_args!("cannot be written, as {holder} takes its name")) }
pub(crate) fn inaccessible(path: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::new(path, source.kind(), format_args!("cannot be accessed: {source}")) }

pub(crate) async fn blocking<T: Send + 'static>(path: &Path, work: impl FnOnce() -> Result<T, ProjectError> + Send + 'static) -> Result<T, ProjectError> {
    spawn_blocking(work).await.unwrap_or_else(|stopped| Err(inaccessible(path)(stopped.into())))
}
