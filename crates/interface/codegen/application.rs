use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use sysexits::ExitCode;
use zirbana_document::application::App;
use zirbana_document::application::source::Source;
use zirbana_document::names::Name;

use crate::Artifact;
use crate::error::{RustModuleHolder, ToolFailure};

mod access;
mod csharp;
mod project;
mod python;
mod rust;
mod typescript;

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub struct CSharpNamespace(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp { namespace: Option<CSharpNamespace> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub path: PathBuf,
    pub target: Target,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr>,
    pub compiler_root: Option<&'root Path>,
}

#[derive(Debug, Clone, Copy)]
pub struct Workspace<'root> {
    root: &'root Path,
    toolchain: Toolchain<'root>,
}

impl<'root> Workspace<'root> {
    #[must_use]
    pub const fn new(root: &'root Path) -> Self { Self { root, toolchain: Toolchain { path: None, compiler_root: None } } }

    #[must_use]
    pub const fn with_toolchain(self, toolchain: Toolchain<'root>) -> Self { Self { toolchain, ..self } }

    pub async fn locate(&self, source: &Source) -> Result<Option<Placement>, ProjectError> { project::locate(self, source).await }

    pub async fn locate_all<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, Placement)>, NEVec<(Name, ProjectError)>> { project::locate_all(self, apps).await }

    pub async fn generate(&self, app: &App) -> Result<Option<Artifact>, ProjectError> { self.locate(&app.source).await.map(|placed| placed.map(|placement| placement.render(app))) }
}

impl Placement {
    #[must_use]
    pub fn render(self, app: &App) -> Artifact { Artifact { path: self.path, source: self.target.render(app) } }
}

impl Target {
    #[must_use]
    pub fn render(&self, app: &App) -> String {
        let access = access::Access::from(app);
        match self {
            Self::TypeScript => typescript::written(app, &access),
            Self::JavaScript => typescript::javascript(app, &access),
            Self::Python => python::written(app, access),
            Self::Rust => rust::written(app, access),
            Self::CSharp { namespace } => csharp::written(app, access, namespace.as_ref().map_or("", CSharpNamespace::as_str)),
        }
    }
}

impl CSharpNamespace {
    #[must_use]
    pub fn from_root(root: &str) -> Option<Self> { project::namespace(root).map(Self) }

    #[must_use]
    pub fn as_str(&self) -> &str { &self.0 }
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("`{}` is no project as its build backend reads one: TOML holding `[project].name`, with `[build-system]` and `[tool]` in the forms each backend states", config.display())]
    Pyproject { config: PathBuf, source: Box<toml::de::Error> },
    #[error("`{}` selects Python build backend `{backend}`, for which package placement is unavailable", config.display())]
    PythonBackend { config: PathBuf, backend: String },
    #[error("`{}` declares several Python packages where the resources could go: {packages:?}", config.display())]
    PythonPackages { config: PathBuf, packages: Vec<String> },
    #[error("`{}` names the same imports as packages and namespaces: {imports:?}", config.display())]
    PythonImportOverlap { config: PathBuf, imports: Vec<String> },
    #[error("`{}` declares neither a project name nor a Poetry package name", config.display())]
    PythonProjectName { config: PathBuf },
    #[error("a generated package in `{}` would shadow the existing Python module `{}`", package.display(), module.display())]
    PythonShadow { package: PathBuf, module: PathBuf },
    #[error("{tool} could not evaluate `{}`", project.display())]
    Tool {
        tool: &'static str,
        project: PathBuf,
        #[source]
        cause: ToolFailure,
    },
    #[error("`{}` excludes `{}` from C# compilation{framework}", project.display(), target.display(), framework = framework.as_ref().map_or_else(String::new, |name| format!(" for {name}")))]
    DotnetExcluded { project: PathBuf, target: PathBuf, framework: Option<String> },
    #[error("`{}` sets rootDir `{}`, which holds no `{}`", config.display(), root.display(), target.display())]
    TypeScriptExcluded { config: PathBuf, root: PathBuf, target: PathBuf },
    #[error("`{}` has several candidate projects: {candidates:?}", project.display())]
    Ambiguous { project: PathBuf, candidates: Vec<PathBuf> },
    #[error("`{}` produces different root namespaces: {namespaces:?}", project.display())]
    Namespaces { project: PathBuf, namespaces: Vec<String> },
    #[error("`{}` declares no package of its own folder", manifest.display())]
    CargoPackage { manifest: PathBuf },
    #[error(
        "`{}` {}; available binaries: {available:?}",
        manifest.display(),
        bin.as_ref().map_or_else(|| "has no library and no unique binary; set `bin`".to_owned(), |bin| format!("has no binary `{bin}`")),
    )]
    CargoTarget { manifest: PathBuf, bin: Option<String>, available: Vec<String> },
    #[error("cannot generate bindings for `{}` because {holder} takes the name `backend`", manifest.display())]
    CargoModule { manifest: PathBuf, holder: RustModuleHolder },
    #[error("could not read or evaluate project `{}`", project.display())]
    Project { project: PathBuf, source: std::io::Error },
    #[error("generated path `{}` escapes workspace `{}`", target.display(), workspace.display())]
    Escapes { workspace: PathBuf, target: PathBuf },
    #[error("apps `{first}` and `{second}` both write `{}`", target.display())]
    Shared { first: Name, second: Name, target: PathBuf },
}

impl From<&ProjectError> for ExitCode {
    fn from(error: &ProjectError) -> Self {
        match error {
            ProjectError::Project { source, .. } => source.kind().into(),
            ProjectError::Tool { cause: ToolFailure::Unavailable(_), .. } => Self::Unavailable,
            ProjectError::Tool { cause: ToolFailure::Output(_) | ToolFailure::Input(_) | ToolFailure::Incomplete(_), .. } => Self::Software,
            ProjectError::Shared { .. } | ProjectError::PythonShadow { .. } => Self::CantCreat,
            ProjectError::Pyproject { .. }
            | ProjectError::PythonBackend { .. }
            | ProjectError::PythonPackages { .. }
            | ProjectError::PythonImportOverlap { .. }
            | ProjectError::PythonProjectName { .. }
            | ProjectError::Tool { cause: ToolFailure::Exited { .. } | ToolFailure::Diagnostic(_), .. }
            | ProjectError::DotnetExcluded { .. }
            | ProjectError::TypeScriptExcluded { .. }
            | ProjectError::Ambiguous { .. }
            | ProjectError::Namespaces { .. }
            | ProjectError::CargoPackage { .. }
            | ProjectError::CargoModule { .. }
            | ProjectError::CargoTarget { .. }
            | ProjectError::Escapes { .. } => Self::DataErr,
        }
    }
}
