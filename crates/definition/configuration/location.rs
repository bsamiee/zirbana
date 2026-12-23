use core::iter;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::names::Name;

use self::typescript::Discovery;
use crate::errors::{ProjectError, ToolFailure};
use crate::variables::Variables;

// --- [MODULES] -------------------------------------------------------------------------

mod cargo;
mod dotnet;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SourceTree<'root> {
    root: &'root Path,
    toolchain: Toolchain<'root>,
}

impl<'root> SourceTree<'root> {
    #[must_use]
    pub const fn new(root: &'root Path) -> Self { Self { root, toolchain: Toolchain { path: None, compiler_root: None } } }

    pub(crate) const fn root(&self) -> &'root Path { self.root }

    #[must_use]
    pub const fn with_toolchain(self, toolchain: Toolchain<'root>) -> Self { Self { toolchain, ..self } }

    pub async fn locate(&self, source: &Source) -> Result<Option<GeneratedFile>, ProjectError> { self.resolve([source]).await.pop().transpose().map(|located| located.flatten().map(|(file, _)| file)) }

    pub async fn locate_all<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, GeneratedFile)>, NEVec<(Name, ProjectError)>> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let located = self.resolve(apps.iter().map(|app| &app.source)).await;
        let mut owners = BTreeMap::new();
        let (files, errors): (Vec<_>, Vec<_>) = iter::zip(apps, located)
            .filter_map(|(app, located)| located.transpose().map(|located| (app, located)))
            .map(|(app, located)| {
                let name = app.id.name();
                match located.map(|(file, canonical)| (file, owners.entry(canonical))) {
                    Ok((file, Entry::Vacant(entry))) => {
                        entry.insert(name);
                        Ok((app, file))
                    }
                    Ok((file, Entry::Occupied(entry))) => Err((name.clone(), ProjectError::Shared { first: (*entry.get()).clone(), second: name.clone(), target: self.root.join(file.path) })),
                    Err(error) => Err((name.clone(), error)),
                }
            })
            .partition_result();
        NEVec::try_from_vec(errors).map_or(Ok(files), Err)
    }

    async fn resolve<'source>(&self, sources: impl IntoIterator<Item = &'source Source>) -> Vec<Result<Option<(GeneratedFile, PathBuf)>, ProjectError>> {
        let root = match fs_err::tokio::canonicalize(self.root).await.map_err(on(self.root)) {
            Ok(root) => root,
            Err(error) => return vec![Err(error)],
        };
        let (mut projects, mut requests, mut found) = (cargo::Projects::default(), Vec::new(), Vec::new());
        for source in sources {
            found.push(match projects.place(source, &root, self.toolchain).await {
                Ok(Discovery::Configured(request)) => {
                    requests.push(request);
                    None
                }
                Ok(Discovery::Placed(file)) => Some(Ok(file)),
                Err(error) => Some(Err(error)),
            });
        }
        let mut replies = typescript::locate(&requests, &root, self.toolchain).await.unwrap_or_else(|error| vec![Err(error)]).into_iter();
        let mut located = Vec::with_capacity(found.len());
        for file in found {
            located.push(match file.unwrap_or_else(|| replies.next().transpose()) {
                Ok(file) => relative(&root, file).await,
                Err(error) => Err(error),
            });
        }
        located
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub path: PathBuf,
    pub target: Target,
}

impl GeneratedFile {
    #[must_use]
    pub fn render(&self, app: &App) -> String { self.target.render(app) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp { namespace: Option<CSharpNamespace> },
}

impl Target {
    #[must_use]
    pub fn render(&self, app: &App) -> String {
        let variables = Variables::from(app);
        match self {
            Self::TypeScript => crate::typescript::render(app, &variables, true),
            Self::JavaScript => crate::typescript::render(app, &variables, false),
            Self::Python => crate::python::render(app, variables),
            Self::Rust => crate::rust::render(app, variables),
            Self::CSharp { namespace } => crate::csharp::render(app, variables, namespace.as_ref().map_or("", CSharpNamespace::as_str)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub struct CSharpNamespace(String);

impl CSharpNamespace {
    #[must_use]
    pub fn from_root(root: &str) -> Option<Self> { dotnet::namespace(root).map(Self) }

    #[must_use]
    pub fn as_str(&self) -> &str { &self.0 }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr>,
    pub compiler_root: Option<&'root Path>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl cargo::Projects {
    async fn place(&mut self, source: &Source, root: &Path, toolchain: Toolchain<'_>) -> Result<Discovery, ProjectError> {
        let located = match source.base() {
            Some(Base::Node(package)) => return typescript::discover(&root.join(package.folder.as_path()), root).await,
            Some(Base::Python(package)) => python::locate(&root.join(package.folder.as_path())).await?.map(|path| GeneratedFile { path, target: Target::Python }),
            Some(Base::Rust(krate)) => self.locate(&root.join(krate.folder.as_path()), krate.bin.as_deref(), toolchain).await?.map(|path| GeneratedFile { path, target: Target::Rust }),
            Some(Base::Dotnet(project)) => dotnet::locate(&root.join(project.project.as_path()), toolchain).await?,
            None => match source {
                Source::Files(Files { folder, from: None }) => Some(GeneratedFile { path: root.join(folder.as_path()).join("zirbana/resources.js"), target: Target::JavaScript }),
                _ => None,
            },
        };
        Ok(Discovery::Placed(located))
    }
}

async fn relative(root: &Path, placement: Option<GeneratedFile>) -> Result<Option<(GeneratedFile, PathBuf)>, ProjectError> {
    let Some(GeneratedFile { path, target }) = placement else { return Ok(None) };
    let canonical = canonical_target(&path).await?;
    let inside = canonical.strip_prefix(root).map_err(|_| ProjectError::Escapes { workspace: root.to_owned(), target: path.clone() })?;
    let relative = path.strip_prefix(root).ok().filter(|candidate| candidate.components().all(|component| matches!(component, Component::Normal(_)))).unwrap_or(inside);
    Ok(Some((GeneratedFile { path: relative.into(), target }, canonical)))
}

async fn canonical_target(path: &Path) -> Result<PathBuf, ProjectError> {
    let mut current = path.to_path_buf();
    loop {
        let mut suffix = Vec::new();
        let mut collapsed = false;
        let mut resolved = None;
        for candidate in current.ancestors() {
            match fs_err::tokio::canonicalize(candidate).await {
                Ok(root) => {
                    resolved = Some(root);
                    break;
                }
                Err(error) if error.kind() == ErrorKind::NotFound && fs_err::tokio::symlink_metadata(candidate).await.is_err_and(|missing| missing.kind() == ErrorKind::NotFound) => {
                    match candidate.components().next_back() {
                        Some(Component::Normal(name)) => suffix.push(Some(name.to_owned())),
                        Some(Component::ParentDir) => {
                            collapsed = true;
                            suffix.push(None);
                        }
                        Some(Component::CurDir) => {}
                        _ => return Err(on(candidate)(error)),
                    }
                }
                Err(source) => return Err(on(candidate)(source)),
            }
        }
        let mut root = resolved.ok_or_else(|| on(&current)(ErrorKind::NotFound.into()))?;
        for segment in suffix.into_iter().rev() {
            match segment {
                Some(name) => root.push(name),
                None => {
                    root.pop();
                }
            }
        }
        if !collapsed {
            return Ok(root);
        }
        current = root;
    }
}

pub(super) fn on(project: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Project { project: project.into(), source } }

pub(super) fn tool(project: &Path, tool: &'static str) -> impl FnOnce(ToolFailure) -> ProjectError { move |cause| ProjectError::Tool { tool, project: project.into(), cause } }

pub(super) async fn run(command: Command, project: &Path, name: &'static str, toolchain: Toolchain<'_>, input: Option<&[u8]>) -> Result<Output, ProjectError> {
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    toolchain.path.into_iter().for_each(|path| {
        command.env("PATH", path);
    });
    let failed = |source: io::Error| match source.kind() {
        ErrorKind::NotFound => tool(project, name)(ToolFailure::Unavailable(source.to_string())),
        _ => on(project)(source),
    };
    let (output, written) = match input {
        None => (command.output().await.map_err(failed)?, Ok(())),
        Some(input) => {
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
            let mut stdin = child.stdin.take().ok_or_else(|| tool(project, name)(ToolFailure::Incomplete("input pipe")))?;
            let write = async move { stdin.write_all(input).await };
            let (output, written) = tokio::join!(child.wait_with_output(), write);
            (output.map_err(on(project))?, written)
        }
    };
    if output.status.success() {
        written.map(|()| output).map_err(on(project))
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let diagnostic = [stdout.trim(), stderr.trim()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
        Err(tool(project, name)(ToolFailure::Exited { status: output.status, diagnostic }))
    }
}

pub(crate) fn decode<'json, T>(json: &'json [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'json> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(json))
}
