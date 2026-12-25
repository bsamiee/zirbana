use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::io::empty;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Package, Source};
use zirbana::decoding::read;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::errors::{ProjectError, refused, unread};
use crate::variables::Variables;

// --- [MODULES] -------------------------------------------------------------------------

mod cargo;
mod dotnet;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SourceTree<'root> {
    pub root: &'root Path,
    pub toolchain: Toolchain<'root> = Toolchain { .. },
    pub bound: Option<NonZero<usize>> = None,
}

impl SourceTree<'_> {
    pub async fn locate<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, Result<GeneratedFile, ProjectError>)>, ProjectError> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let root = fs_err::tokio::canonicalize(self.root).await.map_err(unread(self.root))?;
        let slots = Semaphore::new(self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get));
        let workspace = &Workspace { root, toolchain: self.toolchain, slots };
        let at = |package: &Package| workspace.root.join(&*package.path);
        let located = join_all(apps.iter().map(async |app| {
            let file = match &app.source {
                Source::Image(_) => return Ok(None),
                Source::Files(Files { folder, from: None }) => {
                    let folder = workspace.root.join(&**folder);
                    fs_err::tokio::read_dir(&folder).await.map_err(unread(&folder)).map(|_| typescript::script(&folder, true))
                }
                Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => match base {
                    Base::Node(package) => typescript::locate(workspace, &at(package)).await,
                    Base::Python(package) => python::locate(at(package)).await,
                    Base::Rust(krate) => cargo::locate(workspace, &at(&krate.package), krate.bin.as_ref().map(AsRef::as_ref)).await,
                    Base::Dotnet(package) => dotnet::locate(workspace, &at(package)).await,
                },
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

struct Workspace<'root> {
    root: PathBuf,
    toolchain: Toolchain<'root>,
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
        command.envs(self.toolchain.path.map(|path| ("PATH", path)));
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
    CSharp { namespace: String, library: Library },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    Embedded,
    Referenced,
}

impl Target {
    #[must_use]
    pub fn render(&self, app: &App) -> String {
        let variables = Variables::from(app);
        match self {
            Self::TypeScript => crate::typescript::render(&variables, true, None),
            Self::JavaScript => crate::typescript::render(&variables, false, None),
            Self::Python => crate::python::render(&variables, None),
            Self::Rust { library } => crate::rust::render(&variables, *library),
            Self::CSharp { namespace, library } => crate::csharp::render(&variables, namespace, *library),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr> = None,
    pub compiler_root: Option<&'root Path> = None,
}
