use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::{sync::Semaphore, task::spawn_blocking};
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::decoding::read;
use zirbana::names::{Folder, VariableName};
use zirbana_filesystem::existing;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::access::Library;
use crate::descriptions::described;
use crate::errors::{ProjectError, inaccessible, refused};
use crate::protobuf::{Call, Plugin, ProtoError, Protos};
use crate::reader::{Language, Reader};

// --- [MODULES] -------------------------------------------------------------------------

mod cargo;
mod dotnet;
mod python;
mod typescript;

// --- [VALUES] --------------------------------------------------------------------------

const GENERATOR: &str = "the gRPC generator of its language";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr> = None,
    pub compiler_root: Option<&'root Path> = None,
}

#[derive(Debug, Clone, Copy)]
pub struct SourceTree<'root> {
    pub root: &'root Path,
    pub build_root: Option<&'root Path> = None,
    pub toolchain: Toolchain<'root> = Toolchain { .. },
    pub bound: Option<NonZero<usize>> = None,
}

impl SourceTree<'_> {
    pub fn reader_secrets(app: &App) -> impl Iterator<Item = &VariableName> {
        let package = if let Some(Project::Built(Base::Dotnet(package))) = Project::of(app) { Some(package) } else { None };
        package.into_iter().flat_map(|package| package.secrets.keys())
    }

    pub async fn locate<'app, 'secret>(
        &self,
        apps: impl IntoIterator<Item = &'app App>,
        secret: impl Fn(&App, &VariableName) -> Option<&'secret str>,
    ) -> Result<Vec<(&'app App, Result<Reader, ProjectError>)>, ProjectError> {
        let canonical = async |path: &Path| fs_err::tokio::canonicalize(path).await.map_err(inaccessible(path));
        let (root, build) = tokio::join!(canonical(self.root), OptionFuture::from(self.build_root.map(canonical)));
        let (root, build) = (root?, build.transpose()?);
        let bound = self.bound();
        let workspace = &self.workspace(build.unwrap_or_else(|| root.clone()));
        let apps = apps.into_iter().collect_vec();
        let described = &described(apps.iter().copied()).map(|(process, ..)| process).collect_vec();
        let projects = apps.into_iter().filter_map(|app| Some((app, Project::of(app)?)));
        let located = stream::iter(projects).map(async |(app, project)| {
            let origin = match project {
                Project::Served(_) => &root,
                Project::Built(_) => &workspace.root,
            };
            let has_clients = described.iter().any(|process| app.calls(process));
            let reader = async { project.reader(origin, workspace, app, has_clients, &secret).await?.inside(origin).await };
            (app, reader.await.map_err(|error| error.within(origin)))
        });
        Ok(claimed(located.buffered(bound).collect().await))
    }

    pub(crate) fn bound(&self) -> usize { self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get).clamp(1, Semaphore::MAX_PERMITS) }

    pub(crate) fn workspace(&self, root: PathBuf) -> Workspace<'_> { Workspace { root, toolchain: self.toolchain, slots: Semaphore::new(self.bound()) } }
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

    async fn reader<'secret>(
        self,
        origin: &Path,
        workspace: &Workspace<'_>,
        app: &App,
        has_clients: bool,
        secret: &impl Fn(&App, &VariableName) -> Option<&'secret str>,
    ) -> Result<Reader, ProjectError> {
        match self {
            Self::Served(folder) => {
                let folder = origin.join(&**folder);
                fs_err::tokio::read_dir(&folder).await.map(drop).map_err(inaccessible(&folder))?;
                Ok(Reader::within(&folder, Language::JavaScript, Library::Embedded))
            }
            Self::Built(base) => {
                let project = &origin.join(&*base.package().path);
                match base {
                    Base::Node(_) => typescript::locate(workspace, project, matches!(app.source, Source::Files(_))).await,
                    Base::Python(_) => python::locate(workspace, project, has_clients).await,
                    Base::Rust(package) => cargo::locate(workspace, project, package.bin.as_ref().map(AsRef::as_ref), app).await,
                    Base::Dotnet(_) => dotnet::locate(workspace, project, &build_secrets(app, project, secret)?, app).await,
                }
            }
        }
    }
}

type Located<'app> = (&'app App, Result<Reader, ProjectError>);

pub(crate) struct Workspace<'root> {
    pub(crate) root: PathBuf,
    toolchain: Toolchain<'root>,
    slots: Semaphore,
}

impl Workspace<'_> {
    pub(crate) async fn evaluate<T: DeserializeOwned>(&self, command: Command, project: &Path, tool: &'static str, environment: &[(&str, &str)]) -> Result<T, ProjectError> {
        let answer = self.run(command, &[], project, tool, environment).await?;
        read(&answer).map_err(|source| ProjectError::Unavailable { tool, project: project.into(), reason: format!("its answer has another form: {}", diagnostic(environment, source)) })
    }

    pub(crate) async fn stubs(&self, project: &Path, reader: &Reader, protos: &Protos, environment: &[(&str, &str)]) -> Result<Vec<(PathBuf, String)>, ProjectError> {
        let ungenerated = |error: ProtoError| refused(project, format_args!("gets no gRPC client: {error}"));
        let generating = protos.calls(reader).map_err(ungenerated)?.into_iter().map(async |call| match call {
            Call::Plugin { plugin, request } => {
                let answer = self.run(Command::new(self.generator(project, plugin)?), &request, project, GENERATOR, &[]).await?;
                Plugin::files(&answer).map_err(ungenerated)
            }
            Call::Compiler { arguments, descriptors } => dotnet::compile_protos(self, project, &arguments, &descriptors, environment).await,
        });
        let files = join_all(generating).await.into_iter().flatten_ok().collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(files.into_iter().collect())
    }

    fn generator(&self, folder: &Path, plugin: Plugin) -> Result<PathBuf, ProjectError> {
        let programs = match plugin {
            Plugin::Es => "node_modules/.bin",
            Plugin::Python | Plugin::ConnectPython => ".venv/bin",
        };
        let installed = folder.ancestors().take_while(|location| location.starts_with(&self.root)).map(|location| location.join(programs).join(plugin.to_string()));
        let mut installed = installed.map(|program| fs_err::exists(&program).map_err(inaccessible(&program)).map(|exists| exists.then_some(program)));
        Ok(installed.find_map(Result::transpose).transpose()?.unwrap_or_else(|| plugin.to_string().into()))
    }

    async fn run(&self, command: Command, input: &[u8], project: &Path, tool: &'static str, environment: &[(&str, &str)]) -> Result<Vec<u8>, ProjectError> {
        let _permit = self.slots.acquire().await.map_err(|error| inaccessible(project)(io::Error::other(error)))?;
        let program = command.get_program().to_owned();
        let mut command = tokio::process::Command::from(command);
        command.envs(self.toolchain.path.map(|path| ("PATH", path))).envs(environment.iter().copied());
        let process = Process::<io::Error>::spawn(command).map_err(|source| match source.kind() {
            ErrorKind::NotFound => ProjectError::Unavailable { tool, project: project.into(), reason: format!("{source}. Install `{}`, or add its folder to the search path", program.display()) },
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

impl Reader {
    async fn inside(self, root: &Path) -> Result<Self, ProjectError> {
        let (tree, file) = (root.to_owned(), self.path.clone());
        let path = spawn_blocking(move || relative(&tree, &file)).await.map_err(|error| inaccessible(root)(error.into()))??;
        let incomplete_config = self.incomplete_config.map(|config| config.strip_prefix(root).map(Path::to_owned).unwrap_or(config));
        Ok(Self { path, incomplete_config, ..self })
    }
}

pub(crate) fn build_secrets<'app, 'secret>(app: &'app App, project: &Path, secret: &impl Fn(&App, &VariableName) -> Option<&'secret str>) -> Result<Vec<(&'app str, &'secret str)>, ProjectError> {
    let secrets = SourceTree::reader_secrets(app).map(|name| match secret(app, name) {
        Some(value) => Ok((name.as_ref(), value)),
        None => Err(refused(project, format_args!("needs the build secret `{name}` for MSBuild"))),
    });
    secrets.collect()
}

fn claimed(located: Vec<Located<'_>>) -> Vec<Located<'_>> {
    let mut owners = BTreeMap::new();
    let claims = located.into_iter().map(|(app, located)| {
        let reader = located.and_then(|reader| match owners.entry(reader.path.clone()) {
            Entry::Occupied(owner) => Err(ProjectError::Taken { target: reader.path, holder: format!("app `{}`", owner.get()) }),
            Entry::Vacant(owner) => {
                owner.insert(app.id.name());
                Ok(reader)
            }
        });
        (app, reader)
    });
    claims.collect()
}

pub(crate) fn relative(root: &Path, file: &Path) -> Result<PathBuf, ProjectError> {
    let parent = file.ancestors().skip(1).find(|folder| !matches!(existing(fs_err::symlink_metadata(folder)), Ok(None))).unwrap_or(file);
    let real = fs_err::canonicalize(parent).map_err(inaccessible(parent))?.join(file.strip_prefix(parent).unwrap_or(file));
    real.normalize_lexically().ok().and_then(|real| real.strip_prefix(root).ok().map(Path::to_owned)).ok_or_else(|| refused(file, "is outside the source tree"))
}

fn nearest(folder: &Path, root: &Path, names: &[&str]) -> Result<Option<(PathBuf, String)>, ProjectError> {
    let files = folder.ancestors().take_while(|location| location.starts_with(root)).flat_map(|location| names.iter().map(move |name| location.join(name)));
    files.map(|file| existing(fs_err::read_to_string(&file)).map_err(inaccessible(&file)).map(|text| Some((file, text?)))).find_map(Result::transpose).transpose()
}

fn diagnostic(environment: &[(&str, &str)], detail: impl fmt::Display) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match environment.iter().find(|(_, value)| !value.is_empty()) {
        Some((name, _)) => write!(formatter, "(details withheld because `{name}` is private)"),
        None => detail.fmt(formatter),
    })
}
