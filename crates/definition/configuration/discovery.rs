use core::{fmt, num::NonZero};
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::decoding::read;
use zirbana::names::{Folder, VariableName};
use zirbana::project::Document;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::errors::{ProjectError, blocking, inaccessible, refused};
use crate::reader::{Language, Reader};

// --- [MODULES] -------------------------------------------------------------------------

mod cargo;
mod dotnet;
mod python;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct SourceTree<'root> {
    pub root: &'root Path,
    pub document: &'root Document,
    pub build_root: Option<&'root Path> = None,
    pub path: Option<&'root OsStr> = None,
    pub bound: Option<NonZero<usize>> = None,
    pub secret: Option<&'root (dyn Fn(&App, &VariableName) -> Option<String> + Sync)> = None,
}

impl fmt::Debug for SourceTree<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("SourceTree").field("root", &self.root).field("build_root", &self.build_root).finish_non_exhaustive() }
}

impl SourceTree<'_> {
    pub fn reader_secrets(app: &App) -> impl Iterator<Item = &VariableName> {
        let package = if let Some(Project::Built(Base::Dotnet(package))) = Project::of(app) { Some(package) } else { None };
        package.into_iter().flat_map(|package| package.secrets.keys())
    }

    pub async fn locate<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, Result<Reader, ProjectError>)>, ProjectError> {
        let canonical = async |path: &Path| fs_err::tokio::canonicalize(path).await.map_err(inaccessible(path));
        let root = &canonical(self.root).await?;
        let workspace = &self.workspace(canonical(self.build_root.unwrap_or(self.root)).await?);
        let described = self.described().map(|(process, ..)| process).collect_vec();
        let locating = apps.into_iter().filter_map(|app| Some((app, Project::of(app)?))).map(async |(app, project)| {
            let origin = if let Project::Served(_) = project { root } else { &workspace.root };
            let locating = async {
                let reader = match project {
                    Project::Served(folder) => {
                        let folder = origin.join(&**folder);
                        drop(fs_err::tokio::read_dir(&folder).await.map_err(inaccessible(&folder))?);
                        Ok(Reader::within(&folder, Language::JavaScript, []))
                    }
                    Project::Built(base) => {
                        let project = &origin.join(&*base.package().path);
                        match base {
                            Base::Node(_) => typescript::locate(workspace, project, self.root, matches!(app.source, Source::Files(_))).await,
                            Base::Python(_) => python::locate(workspace, project, described.iter().any(|process| app.calls(process))).await,
                            Base::Rust(package) => cargo::locate(workspace, project, package.bin.as_ref().map(AsRef::as_ref), app).await,
                            Base::Dotnet(_) => dotnet::locate(workspace, project, &self.build_secrets(app, project)?, app).await,
                        }
                    }
                }?;
                let (tree, file) = (origin.clone(), reader.path.clone());
                let path = blocking(origin, move || relative(&tree, &file)).await?;
                let incomplete_config = reader.incomplete_config.map(|config| config.strip_prefix(origin).map(Path::to_owned).unwrap_or(config));
                Ok::<_, ProjectError>(Reader { path, incomplete_config, ..reader })
            };
            (app, locating.await.map_err(|error| error.within(origin).of(app.id.name())))
        });
        Ok(join_all(locating).await)
    }

    pub(crate) fn workspace(&self, root: PathBuf) -> Workspace<'_> {
        let bound = self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get);
        Workspace { root, path: self.path, slots: Semaphore::new(bound.min(Semaphore::MAX_PERMITS)) }
    }

    pub(crate) fn build_secrets<'app>(&self, app: &'app App, project: &Path) -> Result<Vec<(&'app str, String)>, ProjectError> {
        let secrets = Self::reader_secrets(app)
            .map(|name| Ok((name.as_ref(), self.secret.and_then(|secret| secret(app, name)).ok_or_else(|| refused(project, format_args!("needs the build secret `{name}` for MSBuild")))?)));
        secrets.collect()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Project<'app> {
    Served(&'app Folder),
    Built(&'app Base),
}

impl<'app> Project<'app> {
    pub(crate) fn of(app: &'app App) -> Option<Self> {
        match &app.source {
            Source::Image(_) | Source::Dockerfile(_) => None,
            Source::Files(Files { folder, from: None }) => Some(Self::Served(folder)),
            Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => match base {
                Base::Dotnet(project) if project.path.extension().is_some_and(|extension| ["fsproj", "vbproj"].iter().any(|other| extension.eq_ignore_ascii_case(other))) => None,
                Base::Node(_) | Base::Python(_) | Base::Rust(_) | Base::Dotnet(_) => Some(Self::Built(base)),
            },
        }
    }
}

pub(crate) struct Workspace<'root> {
    pub(crate) root: PathBuf,
    path: Option<&'root OsStr>,
    slots: Semaphore,
}

impl Workspace<'_> {
    pub(crate) async fn evaluate<T: DeserializeOwned>(&self, command: Command, project: &Path, tool: &str, environment: &[(&str, String)]) -> Result<T, ProjectError> {
        let answer = self.run(command, &[], project, tool, environment).await?;
        read(&answer).map_err(|error| ProjectError::new(project, ErrorKind::Other, format_args!("cannot be evaluated by {tool}, whose answer has another form: {}", diagnostic(environment, error))))
    }

    pub(crate) async fn run(&self, command: Command, input: &[u8], project: &Path, tool: &str, environment: &[(&str, String)]) -> Result<Vec<u8>, ProjectError> {
        let _permit = self.slots.acquire().await.map_err(|error| inaccessible(project)(io::Error::other(error)))?;
        let program = command.get_program().to_owned();
        let mut command = tokio::process::Command::from(command);
        command.envs(self.path.map(|path| ("PATH", path))).envs(environment.iter().map(|(name, value)| (name, value)));
        let process = Process::<io::Error>::spawn(command).map_err(|source| match source.kind() {
            ErrorKind::NotFound =>
                ProjectError::new(project, ErrorKind::Other, format_args!("cannot be evaluated by {tool}: {source}. Install `{}`, or add its folder to the search path", program.display())),
            _ => inaccessible(project)(source),
        })?;
        let CommandOutput { status, stdout, stderr } = process.output(input).await.map_err(inaccessible(project))?;
        (status == ExitStatus::Exited(0)).ok_or_else(|| {
            let streams = [&stdout, &stderr].into_iter().map(|bytes| String::from_utf8_lossy(bytes)).filter(|text| !text.trim().is_empty());
            let output = streams.format_with("\n", |text, format| format(&text.trim()));
            refused(project, format_args!("is refused by {tool}, which {status}: {}", diagnostic(environment, output)))
        })?;
        Ok(stdout)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn relative(root: &Path, file: &Path) -> Result<PathBuf, ProjectError> {
    let parent = file.ancestors().skip(1).find(|folder| !matches!(existing(fs_err::symlink_metadata(folder)), Ok(None))).unwrap_or(file);
    let real = fs_err::canonicalize(parent).map_err(inaccessible(parent))?.join(file.strip_prefix(parent).unwrap_or(file));
    real.normalize_lexically().ok().and_then(|real| real.strip_prefix(root).ok().map(Path::to_owned)).ok_or_else(|| refused(file, "is outside the source tree"))
}

pub(crate) fn first(paths: impl IntoIterator<Item = PathBuf>, is_wanted: fn(&Metadata) -> bool) -> Result<Option<PathBuf>, ProjectError> {
    let mut paths = paths.into_iter().map(|path| match existing(fs_err::metadata(&path)) {
        Ok(metadata) => Ok(metadata.is_some_and(|metadata| is_wanted(&metadata)).then_some(path)),
        Err(source) => Err(inaccessible(&path)(source)),
    });
    paths.find_map(Result::transpose).transpose()
}

fn nearest(folder: &Path, root: &Path, names: &[&str]) -> Result<Option<(PathBuf, String)>, ProjectError> {
    let files = folder.ancestors().take_while(|location| location.starts_with(root)).flat_map(|location| names.iter().map(move |name| location.join(name)));
    files.map(|file| existing(fs_err::read_to_string(&file)).map_err(inaccessible(&file)).map(|text| Some((file, text?)))).find_map(Result::transpose).transpose()
}

fn diagnostic(environment: &[(&str, String)], detail: impl fmt::Display) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match environment.iter().find(|(_, value)| !value.is_empty()) {
        Some((name, _)) => write!(formatter, "(details withheld because `{name}` is private)"),
        None => detail.fmt(formatter),
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use dotnet::compile_protos;
