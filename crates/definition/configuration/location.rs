use core::fmt::Display;
use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use futures::future::join_all;
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::io::empty;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::decoding::read;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

// --- [MODULES] -------------------------------------------------------------------------

mod cargo;
mod dotnet;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SourceTree<'root> {
    pub root: &'root Path,
    pub search_path: Option<&'root OsStr> = None,
    pub compiler_root: Option<&'root Path> = None,
    pub bound: Option<NonZero<usize>> = None,
}

impl SourceTree<'_> {
    pub async fn locate<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, Result<GeneratedFile, ProjectError>)>, ProjectError> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let root = fs_err::tokio::canonicalize(self.root).await.map_err(unread(self.root))?;
        let slots = Semaphore::new(self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get));
        let workspace = &Workspace { tree: self, root, slots };
        let located = join_all(apps.iter().map(async |app| {
            let file = match &app.source {
                Source::Image(_) => return Ok(None),
                Source::Files(Files { folder, from: None }) => {
                    let folder = workspace.root.join(&**folder);
                    fs_err::tokio::read_dir(&folder).await.map_err(unread(&folder)).map(|_| typescript::script(&folder, true))
                }
                Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => {
                    let project = workspace.root.join(&*base.package().path);
                    match base {
                        Base::Node(_) => typescript::locate(workspace, &project).await,
                        Base::Python(_) => python::locate(project).await,
                        Base::Rust(krate) => cargo::locate(workspace, &project, krate.bin.as_ref().map(AsRef::as_ref)).await,
                        Base::Dotnet(_) => dotnet::locate(workspace, &project).await,
                    }
                }
            }?;
            workspace.inside(file).await.map(Some)
        }))
        .await;
        let mut holders = BTreeMap::new();
        let files = iter::zip(apps, located).filter_map(|(app, located)| {
            let file = located.transpose()?.and_then(|file| match holders.insert(file.path.clone(), app.id.name()) {
                Some(holder) => Err(ProjectError::Taken { target: file.path, holder: format!("app `{holder}`") }),
                None => Ok(file),
            });
            Some((app, file.map_err(|error| error.within(&workspace.root))))
        });
        Ok(files.collect())
    }
}

struct Workspace<'tree> {
    tree: &'tree SourceTree<'tree>,
    root: PathBuf,
    slots: Semaphore,
}

impl Workspace<'_> {
    async fn inside(&self, GeneratedFile { path, target }: GeneratedFile) -> Result<GeneratedFile, ProjectError> {
        let file = path.clone();
        let resolved = spawn_blocking(move || {
            let held = file.ancestors().skip(1).find(|folder| !matches!(existing(fs_err::symlink_metadata(folder)), Ok(None))).unwrap_or(&file);
            fs_err::canonicalize(held).map(|real| real.join(file.strip_prefix(held).unwrap_or(&file)))
        });
        let real = resolved.await.map_err(io::Error::from).flatten().map_err(unread(&path))?;
        let inside = real.strip_prefix(&self.root).map_err(|_| refused(&path, "is outside the source tree"))?;
        Ok(GeneratedFile { path: inside.to_owned(), target })
    }

    async fn evaluated<T: DeserializeOwned>(&self, command: Command, project: &Path, tool: &'static str) -> Result<T, ProjectError> {
        let unavailable = |reason: String| ProjectError::Unavailable { tool, project: project.into(), reason };
        let _permit = self.slots.acquire().await.map_err(|error| unread(project)(io::Error::other(error)))?;
        let mut command = tokio::process::Command::from(command);
        command.envs(self.tree.search_path.map(|path| ("PATH", path)));
        let process = Process::spawn(&mut command).map_err(|source| match source.kind() {
            ErrorKind::NotFound => unavailable(format!("{source}. Install `{}`, or add its folder to the search path", command.as_std().get_program().display())),
            _ => unread(project)(source),
        })?;
        let CommandOutput { status, stdout, stderr } = process.output(empty()).await.map_err(unread(project))?;
        let printed = || [&stdout, &stderr].map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned()).into_iter().filter(|text| !text.is_empty()).format("\n").to_string();
        (status == ExitStatus::Exited(0)).ok_or_else(|| refused(project, format_args!("is refused by {tool}, which {status}: {}", printed())))?;
        read(&stdout).map_err(|source| unavailable(format!("its answer has another form: {source}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub path: PathBuf,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    TypeScript,
    JavaScript,
    Python,
    Rust { library: Library },
    CSharp { library: Library },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Library {
    Embedded,
    Referenced,
}

impl Target {
    #[must_use]
    pub fn render(&self, app: &App) -> String {
        match self {
            Self::TypeScript => crate::typescript::render(app, true, None),
            Self::JavaScript => crate::typescript::render(app, false, None),
            Self::Python => crate::python::render(app, None),
            Self::Rust { library } => crate::rust::render(app, *library),
            Self::CSharp { library } => crate::csharp::render(app, *library),
        }
    }
}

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
}

impl ProjectError {
    pub(crate) fn within(mut self, root: &Path) -> Self {
        let (named, stated) = match &mut self {
            Self::Refused { project: named, reason: stated } | Self::Unavailable { project: named, reason: stated, .. } | Self::Taken { target: named, holder: stated } => (named, Some(stated)),
            Self::Inaccessible { path: named, .. } => (named, None),
        };
        if let Ok(inside) = named.strip_prefix(root) {
            *named = if inside.as_os_str().is_empty() { ".".into() } else { inside.into() };
        }
        stated.into_iter().for_each(|text| *text = text.replace(&format!("{}/", root.display()), ""));
        self
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(project: &Path, reason: impl Display) -> ProjectError { ProjectError::Refused { project: project.into(), reason: reason.to_string() } }

pub(crate) fn unread(path: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Inaccessible { path: path.into(), source: Arc::new(source) } }
