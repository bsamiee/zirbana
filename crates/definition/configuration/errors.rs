use std::path::PathBuf;
use std::process::ExitStatus;

use zirbana::names::Name;

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[error("cannot generate bindings for `{}` because {holder} takes the name `resources`", manifest.display())]
    CargoModule { manifest: PathBuf, holder: RustModuleHolder },
    #[error("could not read or evaluate project `{}`", project.display())]
    Project { project: PathBuf, source: std::io::Error },
    #[error("generated path `{}` escapes workspace `{}`", target.display(), workspace.display())]
    Escapes { workspace: PathBuf, target: PathBuf },
    #[error("apps `{first}` and `{second}` both write `{}`", target.display())]
    Shared { first: Name, second: Name, target: PathBuf },
}

#[derive(Debug, derive_more::Display)]
pub enum RustModuleHolder {
    #[display("its library")]
    Library,
    #[display("its dependency `{_0}`")]
    Dependency(String),
    #[display("its own module `{}`", _0.display())]
    Module(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum ToolFailure {
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("exited with {status}: {diagnostic}")]
    Exited { status: ExitStatus, diagnostic: String },
    #[error("{0}")]
    Diagnostic(String),
    #[error("printed malformed project data")]
    Output(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("could not encode project input")]
    Input(#[source] serde_json::Error),
    #[error("printed an incomplete result: {0}")]
    Incomplete(&'static str),
}
