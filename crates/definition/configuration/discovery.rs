use core::{fmt, iter, num::NonZero};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{collections::BTreeMap, collections::BTreeSet, collections::btree_map::Entry, ffi::OsStr};

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use serde::de::DeserializeOwned;
use tokio::{io::empty, sync::Semaphore, task::spawn_blocking};
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::decoding::read;
use zirbana::names::{Folder, VariableName};
use zirbana::project::Document;
use zirbana::resource::Request;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::errors::{ProjectError, inaccessible, refused};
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
    pub build_root: Option<&'root Path> = None,
    pub toolchain: Toolchain<'root> = Toolchain { .. },
    pub bound: Option<NonZero<usize>> = None,
}

impl SourceTree<'_> {
    pub fn reader_secrets(app: &App) -> impl Iterator<Item = &VariableName> {
        let package = if let Some(Either::Left(Base::Dotnet(package))) = Self::reader(app) { Some(package) } else { None };
        package.into_iter().flat_map(|package| package.secrets.keys())
    }

    pub(super) fn reader(app: &App) -> Option<Either<&Base, &Folder>> {
        match &app.source {
            Source::Image(_) | Source::Dockerfile(_) => None,
            Source::Files(Files { folder, from: None }) => Some(Either::Right(folder)),
            Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => match base {
                Base::Dotnet(project) if project.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fsproj") || ext.eq_ignore_ascii_case("vbproj")) => None,
                Base::Node(_) | Base::Python(_) | Base::Rust(_) | Base::Dotnet(_) => Some(Either::Left(base)),
            },
        }
    }

    pub async fn locate<'app, 'held>(
        &self,
        apps: impl IntoIterator<Item = &'app App>,
        held: impl Fn(&App, &VariableName) -> Option<&'held str>,
    ) -> Result<Vec<(&'app App, Result<Reader, ProjectError>)>, ProjectError> {
        let apps = apps.into_iter().filter_map(|app| Some((app, Self::reader(app)?)));
        let canonical = async |path: &Path| fs_err::tokio::canonicalize(path).await.map_err(inaccessible(path));
        let build = OptionFuture::from(self.build_root.map(canonical));
        let (root, build) = tokio::join!(canonical(self.root), build);
        let (root, build) = (root?, build.transpose()?);
        let bound = self.bound.or_else(|| std::thread::available_parallelism().ok()).map_or(1, NonZero::get).clamp(1, Semaphore::MAX_PERMITS);
        let workspace = &Workspace { root: build.unwrap_or_else(|| root.clone()), toolchain: self.toolchain, slots: Semaphore::new(bound) };
        let located = stream::iter(apps)
            .map(async |(app, source)| {
                let origin = source.either(|_| &workspace.root, |_| &root);
                let finding = async {
                    let file = match source {
                        Either::Right(folder) => {
                            let folder = origin.join(&**folder);
                            fs_err::tokio::read_dir(&folder).await.map_err(inaccessible(&folder)).map(|_| Reader::within(&folder, Target::JavaScript, Library::Embedded))
                        }
                        Either::Left(base) => {
                            let project = origin.join(&*base.package().path);
                            match base {
                                Base::Node(_) => typescript::locate(workspace, &project).await,
                                Base::Python(_) => python::locate(workspace, project).await,
                                Base::Rust(krate) => cargo::locate(workspace, &project, krate.bin.as_ref().map(AsRef::as_ref), app).await,
                                Base::Dotnet(package) => {
                                    let names = package
                                        .secrets
                                        .keys()
                                        .map(|name| held(app, name).map(|value| (name.as_ref(), value)).ok_or_else(|| refused(&project, format_args!("needs the build secret `{name}` for MSBuild"))))
                                        .collect::<Result<Vec<_>, _>>()?;
                                    dotnet::locate(workspace, &project, &names, app).await
                                }
                            }
                        }
                    }?;
                    file.inside(origin).await
                };
                (app, finding.await.map_err(|error| error.within(origin)))
            })
            .buffered(bound);
        let mut owners = BTreeMap::new();
        Ok(located
            .map(|(app, located)| {
                let file = located.and_then(|file| match owners.entry(file.path.clone()) {
                    Entry::Occupied(owner) => Err(ProjectError::Taken { target: file.path, holder: format!("app `{}`", owner.get()) }),
                    Entry::Vacant(owner) => {
                        owner.insert(app.id.name());
                        Ok(file)
                    }
                });
                (app, file)
            })
            .collect()
            .await)
    }
}

struct Workspace<'root> {
    root: PathBuf,
    toolchain: Toolchain<'root>,
    slots: Semaphore,
}

impl Workspace<'_> {
    async fn evaluate<T: DeserializeOwned>(&self, command: Command, project: &Path, tool: &'static str, environment: &[(&str, &str)]) -> Result<T, ProjectError> {
        let unavailable = |reason: String| ProjectError::Unavailable { tool, project: project.into(), reason };
        let _permit = self.slots.acquire().await.map_err(|error| inaccessible(project)(io::Error::other(error)))?;
        let mut command = tokio::process::Command::from(command);
        command.envs(self.toolchain.path.map(|path| ("PATH", path))).envs(environment.iter().copied());
        let process = Process::spawn(&mut command).map_err(|source| match source.kind() {
            ErrorKind::NotFound => unavailable(format!("{source}. Install `{}`, or add its folder to the search path", command.as_std().get_program().display())),
            _ => inaccessible(project)(source),
        })?;
        let CommandOutput { status, stdout, stderr } = process.output(empty()).await.map_err(inaccessible(project))?;
        (status == ExitStatus::Exited(0)).ok_or_else(|| {
            let streams = [&stdout, &stderr].into_iter().map(|bytes| String::from_utf8_lossy(bytes)).filter(|text| !text.trim().is_empty());
            let output = streams.format_with("\n", |text, format| format(&text.trim()));
            refused(project, format_args!("is refused by {tool}, which {status}: {}", diagnostic(environment, output)))
        })?;
        read(&stdout).map_err(|source| unavailable(format!("its answer has another form: {}", diagnostic(environment, source))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    pub path: PathBuf,
    pub target: Target,
    pub library: Library = Library::Embedded,
    pub features: BTreeSet<String> = BTreeSet::new(),
}

impl Reader {
    fn within(parent: &Path, target: Target, library: Library) -> Self {
        let Layout { folder, reader, .. } = target.layout();
        Self { path: parent.join(folder).join(reader), target, library, .. }
    }

    async fn inside(self, root: &Path) -> Result<Self, ProjectError> {
        let (tree, file) = (root.to_owned(), self.path.clone());
        let path = spawn_blocking(move || relative(&tree, &file)).await.map_err(|error| inaccessible(root)(error.into()))??;
        Ok(Self { path, ..self })
    }

    #[must_use]
    pub fn render(&self, document: &Document, app: &App) -> Vec<(PathBuf, String)> {
        let variables = Variables::new(document, app, self.library);
        self.files(&variables, self.target.reader(&variables))
    }

    pub(crate) fn files(&self, variables: &Variables<'_>, reader: String) -> Vec<(PathBuf, String)> {
        let Layout { messages, connections, .. } = self.target.layout();
        let beside = iter::chain(connections.zip(self.target.connections(variables)), self.target.messages(variables).map(|text| (messages, text)));
        iter::chain([(self.path.clone(), reader)], beside.map(|(name, text)| (self.path.with_file_name(name), text))).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp,
}

impl Target {
    pub(crate) const fn layout(self) -> Layout {
        match self {
            Self::TypeScript => Layout { folder: "zirbana", reader: "resources.ts", messages: "messages.ts", queries: "queries.ts", connections: None },
            Self::JavaScript => Layout { folder: "zirbana", reader: "resources.js", messages: "messages.d.ts", queries: "queries.js", connections: None },
            Self::Python => Layout { folder: "app_resources", reader: "__init__.py", messages: "messages.py", queries: "queries.py", connections: Some("connections.py") },
            Self::Rust => Layout { folder: "resources", reader: "mod.rs", messages: "messages.rs", queries: "queries.rs", connections: None },
            Self::CSharp => Layout { folder: "zirbana", reader: "Zirbana.g.cs", messages: "Messages.g.cs", queries: "Queries.g.cs", connections: Some("Connections.g.cs") },
        }
    }

    fn files(self, app: &App) -> impl Iterator<Item = &'static str> {
        let Layout { reader, messages, queries, connections, .. } = self.layout();
        let states = |has: fn(&Request) -> bool| app.resources.values().any(has);
        let has_messages = states(|request| request.message().is_some());
        let has_queries = states(|request| matches!(request, Request::Postgres(database) if database.queries.is_some()));
        iter::chain([reader], connections).chain(has_messages.then_some(messages)).chain(has_queries.then_some(queries))
    }

    pub(crate) fn reader(self, variables: &Variables<'_>) -> String {
        match self {
            Self::TypeScript => crate::typescript::render(variables, true),
            Self::JavaScript => crate::typescript::render(variables, false),
            Self::Python => crate::python::render(variables),
            Self::Rust => crate::rust::render(variables),
            Self::CSharp => crate::csharp::render(variables),
        }
    }

    fn connections(self, variables: &Variables<'_>) -> Option<String> {
        let embedded = match self {
            Self::TypeScript | Self::JavaScript | Self::Rust => None,
            Self::Python => Some(crate::python::embedded_connections(variables)),
            Self::CSharp => Some(crate::csharp::embedded_connections(variables)),
        };
        embedded.filter(|_| variables.library == Library::Embedded)
    }

    fn messages(self, variables: &Variables<'_>) -> Option<String> {
        (!variables.messages.declarations.is_empty()).then(|| match self {
            Self::TypeScript | Self::JavaScript => crate::typescript::messages::render(variables),
            Self::Python => crate::python::messages::render(variables),
            Self::Rust => crate::rust::messages::render(variables),
            Self::CSharp => crate::csharp::messages::render(variables),
        })
    }
}

pub(crate) struct Layout {
    pub(crate) folder: &'static str,
    pub(crate) reader: &'static str,
    pub(crate) messages: &'static str,
    pub(crate) queries: &'static str,
    pub(crate) connections: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    Embedded,
    Referenced,
}

#[derive(Debug, Clone, Copy)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr> = None,
    pub compiler_root: Option<&'root Path> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
