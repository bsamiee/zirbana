use core::iter;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use zirbana::app::App;
use zirbana::app::source::{Base, Files, Source};
use zirbana::names::Name;

use self::typescript::Discovery;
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
                    Ok((file, Entry::Occupied(entry))) => Err((name.clone(), ProjectError::Taken { target: self.root.join(file.path), holder: format!("app `{}`", entry.get()) })),
                    Err(error) => Err((name.clone(), error)),
                }
            })
            .partition_result();
        NEVec::try_from_vec(errors).map_or(Ok(files), Err)
    }

    async fn resolve<'source>(&self, sources: impl IntoIterator<Item = &'source Source>) -> Vec<Result<Option<(GeneratedFile, PathBuf)>, ProjectError>> {
        let root = match fs_err::tokio::canonicalize(self.root).await.map_err(unread(self.root)) {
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
    CSharp { namespace: String },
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
            Self::CSharp { namespace } => crate::csharp::render(app, variables, namespace),
        }
    }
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
    let inside = canonical.strip_prefix(root).map_err(|_| refused(&path, format_args!("is outside workspace `{}`", root.display())))?;
    let relative = path.strip_prefix(root).ok().filter(|candidate| candidate.components().all(|component| matches!(component, Component::Normal(_)))).unwrap_or(inside);
    Ok(Some((GeneratedFile { path: relative.into(), target }, canonical)))
}

async fn canonical_target(path: &Path) -> Result<PathBuf, ProjectError> {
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

async fn run(command: Command, project: &Path, tool: &'static str, toolchain: Toolchain<'_>, input: &[u8]) -> Result<Vec<u8>, ProjectError> {
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true).envs(toolchain.path.map(|path| ("PATH", path))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|source| match source.kind() {
        ErrorKind::NotFound => ProjectError::Unavailable { tool, project: project.into(), reason: source.to_string() },
        _ => unread(project)(source),
    })?;
    let stdin = child.stdin.take();
    let write = async move {
        match stdin {
            Some(mut stdin) => stdin.write_all(input).await,
            None => Ok(()),
        }
    };
    let (output, written) = tokio::join!(child.wait_with_output(), write);
    let Output { status, stdout, stderr } = output.map_err(unread(project))?;
    let printed = || [&stdout, &stderr].map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned()).into_iter().filter(|text| !text.is_empty()).format("\n").to_string();
    status.success().then_some(()).ok_or_else(|| refused(project, format_args!("is refused by {tool}, which exited with {status}: {}", printed())))?;
    written.map(|()| stdout).map_err(unread(project))
}

fn decode<T: DeserializeOwned>(json: &[u8], project: &Path, tool: &'static str) -> Result<T, ProjectError> {
    let decoded = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(json));
    decoded.map_err(|source| ProjectError::Unavailable { tool, project: project.into(), reason: format!("its answer has another form: {source}") })
}
