use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Package, Source};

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
        let folders = &apps.iter().filter_map(|app| if let Some(Base::Node(package)) = app.source.base() { Some(at(package)) } else { None }).collect::<BTreeSet<_>>();
        let scripts = &OnceCell::new();
        let located = join_all(apps.iter().map(|app| &app.source).map(async |source| {
            let file = match (source.base(), source) {
                (Some(Base::Node(package)), _) => scripts.get_or_init(|| typescript::locate(workspace, folders.clone())).await.get(&at(package)).cloned().unwrap_or(Ok(None)),
                (Some(Base::Python(package)), _) => python::locate(&at(package)).await,
                (Some(Base::Rust(krate)), _) => cargo::locate(workspace, &at(&krate.package), krate.bin.as_ref().map(AsRef::as_ref)).await,
                (Some(Base::Dotnet(package)), _) => dotnet::locate(workspace, &at(package)).await,
                (None, Source::Files(Files { folder, .. })) => Ok(Some(typescript::script(&workspace.root.join(&**folder), true))),
                _ => Ok(None),
            }?;
            OptionFuture::from(file.map(|file| workspace.inside(file))).await.transpose()
        }))
        .await;
        let mut holders = BTreeMap::new();
        let files = iter::zip(apps, located).filter_map(|(app, located)| {
            let file = located.transpose()?.and_then(|file| match *holders.entry(file.path.clone()).or_insert(app.id.name()) {
                holder if holder == app.id.name() => Ok(file),
                holder => Err(ProjectError::Taken { target: file.path, holder: format!("app `{holder}`") }),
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
        let folder = path.parent().unwrap_or(&path).to_owned();
        let folder = spawn_blocking(move || real(&folder)).await.map_err(io::Error::from).flatten().map_err(unread(&path))?;
        let inside = folder.strip_prefix(&self.root).map_err(|_| refused(&path, "is outside the source tree"))?;
        Ok(GeneratedFile { path: inside.join(path.file_name().unwrap_or_default()), target })
    }

    async fn evaluated<T: DeserializeOwned>(&self, command: Command, project: &Path, tool: &'static str, input: &[u8]) -> Result<T, ProjectError> {
        let unavailable = |reason: String| ProjectError::Unavailable { tool, project: project.into(), reason };
        let _permit = self.slots.acquire().await.map_err(|error| unread(project)(io::Error::other(error)))?;
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true).envs(self.toolchain.path.map(|path| ("PATH", path))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|source| match source.kind() {
            ErrorKind::NotFound => unavailable(source.to_string()),
            _ => unread(project)(source),
        })?;
        let stdin = child.stdin.take();
        let write = async move { OptionFuture::from(stdin.map(async |mut pipe| pipe.write_all(input).await)).await.transpose() };
        let (output, written) = tokio::join!(child.wait_with_output(), write);
        let Output { status, stdout, stderr } = output.map_err(unread(project))?;
        let printed = || [&stdout, &stderr].map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned()).into_iter().filter(|text| !text.is_empty()).format("\n").to_string();
        status.success().then_some(()).ok_or_else(|| refused(project, format_args!("is refused by {tool}, which exited with {status}: {}", printed())))?;
        written.map_err(unread(project))?;
        serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&stdout)).map_err(|source| unavailable(format!("its answer has another form: {source}")))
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn present<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        found => found.map(Some),
    }
}

fn real(path: &Path) -> io::Result<PathBuf> {
    match (fs_err::canonicalize(path), path.parent(), path.file_name()) {
        (Err(absent), Some(parent), Some(name)) if absent.kind() == ErrorKind::NotFound && fs_err::symlink_metadata(path).is_err() => Ok(real(parent)?.join(name)),
        (found, ..) => found,
    }
}
