use core::{fmt, num::NonZero};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{collections::BTreeMap, collections::btree_map::Entry, ffi::OsStr};

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use serde::de::DeserializeOwned;
use tokio::{io::empty, sync::Semaphore, task::spawn_blocking};
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::decoding::read;
use zirbana::names::{Folder, VariableName};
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
    #[must_use]
    pub fn reader_secrets(app: &App) -> &[VariableName] {
        match Self::reader(app) {
            Some(Either::Left(Base::Dotnet(package))) => &package.secrets,
            _ => &[],
        }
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
        held: impl Fn(&VariableName) -> Option<&'held str>,
    ) -> Result<Vec<(&'app App, Result<GeneratedFile, ProjectError>)>, ProjectError> {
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
                            fs_err::tokio::read_dir(&folder).await.map_err(inaccessible(&folder)).map(|_| typescript::generated_file(&folder, true))
                        }
                        Either::Left(base) => {
                            let project = origin.join(&*base.package().path);
                            match base {
                                Base::Node(_) => typescript::locate(workspace, &project).await,
                                Base::Python(_) => python::locate(project).await,
                                Base::Rust(krate) => cargo::locate(workspace, &project, krate.bin.as_ref().map(AsRef::as_ref)).await,
                                Base::Dotnet(package) => {
                                    let names = package
                                        .secrets
                                        .iter()
                                        .map(|name| held(name).map(|value| (name.as_ref(), value)).ok_or_else(|| refused(&project, format_args!("needs the build secret `{name}` for MSBuild"))))
                                        .collect::<Result<Vec<_>, _>>()?;
                                    dotnet::locate(workspace, &project, &names).await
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
pub struct GeneratedFile {
    pub path: PathBuf,
    pub target: Target,
}

impl GeneratedFile {
    async fn inside(self, root: &Path) -> Result<Self, ProjectError> {
        let Self { path, target } = self;
        let tree = root.to_owned();
        let relative = spawn_blocking(move || Self::relative(&tree, &path)).await.map_err(|error| inaccessible(root)(error.into()))??;
        Ok(Self { path: relative, target })
    }

    pub(super) fn relative(root: &Path, file: &Path) -> Result<PathBuf, ProjectError> {
        let parent = file.ancestors().skip(1).find(|folder| !matches!(existing(fs_err::symlink_metadata(folder)), Ok(None))).unwrap_or(file);
        let real = fs_err::canonicalize(parent).map_err(inaccessible(parent))?.join(file.strip_prefix(parent).unwrap_or(file));
        real.normalize_lexically().ok().and_then(|real| real.strip_prefix(root).ok().map(Path::to_owned)).ok_or_else(|| refused(file, "is outside the source tree"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    TypeScript,
    JavaScript,
    Python,
    Rust { library: Library },
    CSharp { library: Library },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    Embedded,
    Referenced,
}

impl Target {
    #[must_use]
    pub fn render(self, app: &App) -> String {
        let variables = Variables::from(app);
        match self {
            Self::TypeScript => crate::typescript::render(&variables, true, None),
            Self::JavaScript => crate::typescript::render(&variables, false, None),
            Self::Python => crate::python::render(&variables, None),
            Self::Rust { library } => crate::rust::render(&variables, library),
            Self::CSharp { library } => crate::csharp::render(&variables, library),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr> = None,
    pub compiler_root: Option<&'root Path> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn diagnostic(environment: &[(&str, &str)], detail: impl fmt::Display) -> impl fmt::Display {
    fmt::from_fn(move |formatter| match environment.iter().find(|(_, value)| !value.is_empty()) {
        Some((name, _)) => write!(formatter, "(details withheld because `{name}` is private)"),
        None => detail.fmt(formatter),
    })
}
