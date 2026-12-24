use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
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
    bound: Option<NonZero<usize>>,
}

impl<'root> SourceTree<'root> {
    #[must_use]
    pub const fn new(root: &'root Path) -> Self { Self { root, toolchain: Toolchain { path: None, compiler_root: None }, bound: None } }

    pub(crate) const fn root(&self) -> &'root Path { self.root }

    #[must_use]
    pub const fn with_toolchain(self, toolchain: Toolchain<'root>) -> Self { Self { toolchain, ..self } }

    #[must_use]
    pub const fn with_bound(self, bound: NonZero<usize>) -> Self { Self { bound: Some(bound), ..self } }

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
        let queries = sources.into_iter().map(Query::from).collect::<Vec<_>>();
        let root = match fs_err::tokio::canonicalize(self.root).await.map_err(unread(self.root)) {
            Ok(root) => root,
            Err(error) => return vec![Err(error); queries.len()],
        };
        let bound = self.bound.unwrap_or_else(|| std::thread::available_parallelism().unwrap_or(NonZero::<usize>::MIN));
        let slots = Semaphore::new(bound.get());
        let permit = async || slots.acquire().await.map_err(|error| unread(&root)(io::Error::other(error)));
        let (mut nodes, mut crates, mut independent) = (Vec::new(), Vec::new(), Vec::new());
        for query in queries.iter().copied().unique() {
            match query {
                Query::Node(folder) => nodes.push((query, root.join(folder))),
                Query::Rust(folder, bin) => crates.push((query, root.join(folder), bin)),
                Query::Python(_) | Query::Dotnet(_) | Query::Files(_) | Query::Absent => independent.push(query),
            }
        }
        let typescript = async {
            let (mut found, mut requests, mut keys) = (Vec::new(), Vec::new(), Vec::new());
            for (query, folder) in nodes {
                let discovery = async {
                    let _permit = permit().await?;
                    typescript::discover(&folder, &root).await
                }
                .await;
                match discovery {
                    Ok(Discovery::Configured(project)) => {
                        requests.push(project);
                        keys.push(query);
                    }
                    Ok(Discovery::Placed(file)) => found.push((query, Ok(file))),
                    Err(error) => found.push((query, Err(error))),
                }
            }
            let replies = async {
                let _permit = permit().await?;
                typescript::locate(&requests, &root, self.toolchain).await
            }
            .await;
            found.extend(keys.into_iter().enumerate().map(|(index, query)| {
                let reply = match &replies {
                    Ok(replies) => replies.get(index).cloned().unwrap_or_else(|| Err(refused(&root, "TypeScript omitted a requested project"))),
                    Err(error) => Err(error.clone()),
                };
                (query, reply.map(Some))
            }));
            found
        };
        let rust = async {
            let mut projects = cargo::Projects::default();
            let mut found = Vec::new();
            for (query, folder, bin) in crates {
                let located = async {
                    let _permit = permit().await?;
                    projects.locate(&folder, bin, self.toolchain).await
                }
                .await;
                found.push((query, located.map(|placed| placed.map(|(path, library)| GeneratedFile { path, target: Target::Rust { library } }))));
            }
            found
        };
        let resolve = async |query| {
            let file = match query {
                Query::Python(folder) =>
                    async {
                        let _permit = permit().await?;
                        python::locate(&root.join(folder)).await.map(|path| path.map(|path| GeneratedFile { path, target: Target::Python }))
                    }
                    .await,
                Query::Dotnet(project) => dotnet::locate(&root.join(project), self.toolchain, &slots).await,
                Query::Files(folder) => Ok(Some(typescript::script(&root.join(folder), true))),
                _ => Ok(None),
            };
            (query, file)
        };
        let other = join_all(independent.into_iter().map(resolve));
        let (scripts, packages, other) = tokio::join!(typescript, rust, other);
        let mut found = BTreeMap::new();
        for (query, file) in scripts.into_iter().chain(packages).chain(other) {
            found.insert(
                query,
                match file {
                    Ok(file) => relative(&root, file).await,
                    Err(error) => Err(error),
                },
            );
        }
        queries.into_iter().map(|query| found.get(&query).cloned().unwrap_or(Ok(None))).collect()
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
            Self::TypeScript => crate::typescript::render(app, &variables, true, None),
            Self::JavaScript => crate::typescript::render(app, &variables, false, None),
            Self::Python => crate::python::render(app, variables, None),
            Self::Rust { library } => crate::rust::render(app, &variables, *library),
            Self::CSharp { namespace, library } => crate::csharp::render(app, &variables, namespace, *library),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Toolchain<'root> {
    pub path: Option<&'root OsStr>,
    pub compiler_root: Option<&'root Path>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Query<'source> {
    Node(&'source Path),
    Python(&'source Path),
    Rust(&'source Path, Option<&'source str>),
    Dotnet(&'source Path),
    Files(&'source Path),
    Absent,
}

impl<'source> From<&'source Source> for Query<'source> {
    fn from(source: &'source Source) -> Self {
        match source.base() {
            Some(Base::Node(package)) => Self::Node(package.folder.as_path()),
            Some(Base::Python(package)) => Self::Python(package.folder.as_path()),
            Some(Base::Rust(krate)) => Self::Rust(krate.folder.as_path(), krate.bin.as_deref()),
            Some(Base::Dotnet(project)) => Self::Dotnet(project.project.as_path()),
            None => match source {
                Source::Files(Files { folder, from: None }) => Self::Files(folder.as_path()),
                _ => Self::Absent,
            },
        }
    }
}

async fn relative(root: &Path, placement: Option<GeneratedFile>) -> Result<Option<(GeneratedFile, PathBuf)>, ProjectError> {
    let Some(GeneratedFile { path, target }) = placement else { return Ok(None) };
    let canonical = canonical_target(&path).await?;
    let inside = canonical.strip_prefix(root).map_err(|_| refused(&path, format_args!("is outside workspace `{}`", root.display())))?;
    let relative = path.strip_prefix(root).ok().filter(|candidate| candidate.components().all(|component| matches!(component, Component::Normal(_)))).unwrap_or(inside);
    Ok(Some((GeneratedFile { path: relative.into(), target }, canonical)))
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
