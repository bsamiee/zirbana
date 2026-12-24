use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Package, Source};
use zirbana::names::Name;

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
                    Ok((file, Entry::Occupied(entry))) => Err((name.clone(), ProjectError::Taken { target: self.root.join(file.path), holder: format!("app `{}`", entry.get()) })),
                    Err(error) => Err((name.clone(), error)),
                }
            })
            .partition_result();
        NEVec::try_from_vec(errors).map_or(Ok(files), Err)
    }

    async fn resolve<'source>(&self, sources: impl IntoIterator<Item = &'source Source>) -> Vec<Result<Option<(GeneratedFile, PathBuf)>, ProjectError>> {
        let sources = sources.into_iter().collect::<Vec<_>>();
        let root = match fs_err::tokio::canonicalize(self.root).await.map_err(unread(self.root)) {
            Ok(root) => root,
            Err(error) => return vec![Err(error); sources.len()],
        };
        let slots = Semaphore::new(self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get));
        let workspace = &Workspace { root, toolchain: self.toolchain, slots };
        let at = |package: &Package| workspace.root.join(&*package.path);
        let folders = sources.iter().filter_map(|source| if let Some(Base::Node(package)) = source.base() { Some(at(package)) } else { None });
        let scripts = &typescript::locate(workspace, folders.collect()).await;
        let located = sources.into_iter().map(async |source| {
            let file = match (source.base(), source) {
                (Some(Base::Node(package)), _) => scripts.get(&at(package)).cloned().unwrap_or(Ok(None)),
                (Some(Base::Python(package)), _) => python::locate(&at(package)).await,
                (Some(Base::Rust(krate)), _) => cargo::locate(workspace, &at(&krate.package), krate.bin.as_deref()).await,
                (Some(Base::Dotnet(package)), _) => dotnet::locate(workspace, &at(package)).await,
                (None, Source::Files(Files { folder, .. })) => Ok(Some(typescript::script(&workspace.root.join(&**folder), true))),
                _ => Ok(None),
            }?;
            OptionFuture::from(file.map(|file| workspace.inside(file))).await.transpose()
        });
        join_all(located).await
    }
}

struct Workspace<'root> {
    root: PathBuf,
    toolchain: Toolchain<'root>,
    slots: Semaphore,
}

impl Workspace<'_> {
    async fn inside(&self, GeneratedFile { path, target }: GeneratedFile) -> Result<(GeneratedFile, PathBuf), ProjectError> {
        let canonical = canonical_target(&path).await?;
        let inside = canonical.strip_prefix(&self.root).map_err(|_| refused(&path, format_args!("is outside workspace `{}`", self.root.display())))?;
        let relative = path.strip_prefix(&self.root).ok().filter(|candidate| candidate.components().all(|component| matches!(component, Component::Normal(_)))).unwrap_or(inside);
        Ok((GeneratedFile { path: relative.into(), target }, canonical))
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

impl GeneratedFile {
    #[must_use]
    pub fn render(&self, app: &App) -> String { self.target.render(app) }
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

pub(crate) async fn canonical_target(path: &Path) -> Result<PathBuf, ProjectError> {
    let path = path.normalize_lexically().unwrap_or_else(|_| path.to_owned());
    for ancestor in path.ancestors() {
        match fs_err::tokio::canonicalize(ancestor).await {
            Ok(real) => return Ok(path.strip_prefix(ancestor).map_or_else(|_| real.clone(), |rest| real.join(rest))),
            Err(absent) if absent.kind() == ErrorKind::NotFound && !fs_err::tokio::symlink_metadata(ancestor).await.is_ok_and(|held| held.is_symlink()) => (),
            Err(source) => return Err(unread(ancestor)(source)),
        }
    }
    Err(unread(&path)(ErrorKind::NotFound.into()))
}
