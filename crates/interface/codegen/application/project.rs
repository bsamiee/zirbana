use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use zirbana_document::application::App;
use zirbana_document::application::source::{Base, Files, Source};
use zirbana_document::names::Name;

use super::{Placement, ProjectError, Target, Toolchain, Workspace};
use crate::error::ToolFailure;

mod cargo;
mod dotnet;
mod python;

pub(super) use dotnet::namespace;

pub(super) async fn locate(workspace: &Workspace<'_>, source: &Source) -> Result<Option<Placement>, ProjectError> {
    let root = fs_err::tokio::canonicalize(workspace.root).await.map_err(on(workspace.root))?;
    let choice = cargo::Projects::default().place(source, &root, workspace.toolchain).await?;
    let placed = match choice {
        Location::Ready(placement) => placement,
        Location::Node(request) => typescript(&[request], &root, workspace.toolchain).await?.pop().transpose()?,
    };
    relative(&root, placed).await.map(|placed| placed.map(|(placement, _)| placement))
}

pub(super) async fn locate_all<'app>(workspace: &Workspace<'_>, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<(&'app App, Placement)>, NEVec<(Name, ProjectError)>> {
    let mut apps = apps.into_iter().peekable();
    let Some(first) = apps.peek() else {
        return Ok(Vec::new());
    };
    let root = fs_err::tokio::canonicalize(workspace.root).await.map_err(|source| NEVec::new((first.id.name().clone(), on(workspace.root)(source))))?;
    let mut projects = cargo::Projects::default();
    let mut requests = Vec::new();
    let mut outcomes = Vec::new();
    for app in apps {
        let result = match projects.place(&app.source, &root, workspace.toolchain).await {
            Ok(Location::Node(request)) => {
                requests.push(request);
                None
            }
            Ok(Location::Ready(placement)) => Some(Ok(placement)),
            Err(error) => Some(Err(error)),
        };
        outcomes.push((app, result));
    }
    let replies = typescript(&requests, &root, workspace.toolchain).await.unwrap_or_else(|source| vec![Err(source)]);
    let mut replies = replies.into_iter();
    let mut owners = BTreeMap::new();
    let mut placements = Vec::new();
    let mut errors = Vec::new();
    for (app, result) in outcomes {
        let name = app.id.name();
        let result = result.unwrap_or_else(|| replies.next().transpose());
        let result = match result {
            Ok(placement) => relative(&root, placement).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(Some((placement, canonical))) => match owners.entry(canonical) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(name);
                    placements.push((app, placement));
                }
                std::collections::btree_map::Entry::Occupied(entry) =>
                    errors.push((name.clone(), ProjectError::Shared { first: (*entry.get()).clone(), second: name.clone(), target: root.join(placement.path) })),
            },
            Ok(None) => {}
            Err(error) => errors.push((name.clone(), error)),
        }
    }
    NEVec::try_from_vec(errors).map_or(Ok(placements), Err)
}

enum Location {
    Ready(Option<Placement>),
    Node(NodeProject),
}

impl cargo::Projects {
    async fn place(&mut self, source: &Source, root: &Path, toolchain: Toolchain<'_>) -> Result<Location, ProjectError> {
        let located = match source.base() {
            Some(Base::Node(package)) => return node_project(&root.join(package.folder.as_path()), root).await,
            Some(Base::Python(package)) => python::locate(&root.join(package.folder.as_path())).await?.map(|path| Placement { path, target: Target::Python }),
            Some(Base::Rust(krate)) => self.locate(&root.join(krate.folder.as_path()), krate.bin.as_deref(), toolchain).await?.map(|path| Placement { path, target: Target::Rust }),
            Some(Base::Dotnet(project)) => dotnet::locate(&root.join(project.project.as_path()), toolchain).await?,
            None => match source {
                Source::Files(Files { folder, from: None }) => Some(Placement { path: root.join(folder.as_path()).join("zirbana/resources.js"), target: Target::JavaScript }),
                _ => None,
            },
        };
        Ok(Location::Ready(located))
    }
}

async fn relative(root: &Path, placement: Option<Placement>) -> Result<Option<(Placement, PathBuf)>, ProjectError> {
    let Some(Placement { path, target }) = placement else { return Ok(None) };
    let escaped = || ProjectError::Escapes { workspace: root.to_owned(), target: path.clone() };
    let canonical = canonical_target(&path).await?;
    canonical.strip_prefix(root).map_err(|_| escaped())?;
    let relative = path.strip_prefix(root).or_else(|_| canonical.strip_prefix(root)).map_err(|_| escaped())?;
    let relative = if relative.components().all(|component| matches!(component, Component::Normal(_))) { relative } else { canonical.strip_prefix(root).map_err(|_| escaped())? };
    Ok(Some((Placement { path: relative.into(), target }, canonical)))
}

async fn canonical_target(path: &Path) -> Result<PathBuf, ProjectError> {
    let mut suffix = Vec::new();
    for candidate in path.ancestors() {
        match fs_err::tokio::canonicalize(candidate).await {
            Ok(mut root) => {
                root.extend(suffix.into_iter().rev());
                return Ok(root);
            }
            Err(error) if error.kind() == ErrorKind::NotFound && fs_err::tokio::symlink_metadata(candidate).await.is_err_and(|metadata| metadata.kind() == ErrorKind::NotFound) => {
                suffix.extend(candidate.file_name());
            }
            Err(source) => return Err(on(candidate)(source)),
        }
    }
    Err(on(path)(ErrorKind::NotFound.into()))
}

pub(super) fn on(project: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Project { project: project.into(), source } }

pub(super) fn tool(project: &Path, tool: &'static str) -> impl FnOnce(ToolFailure) -> ProjectError { move |cause| ProjectError::Tool { tool, project: project.into(), cause } }

pub(super) async fn run(command: Command, project: &Path, name: &'static str, toolchain: Toolchain<'_>, input: Option<&[u8]>) -> Result<Output, ProjectError> {
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    toolchain.path.into_iter().for_each(|path| {
        command.env("PATH", path);
    });
    let failed = |source: io::Error| match source.kind() {
        ErrorKind::NotFound => tool(project, name)(ToolFailure::Unavailable(source.to_string())),
        _ => on(project)(source),
    };
    let (output, written) = match input {
        None => (command.output().await.map_err(failed)?, Ok(())),
        Some(input) => {
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
            let mut stdin = child.stdin.take().ok_or_else(|| tool(project, name)(ToolFailure::Incomplete("input pipe")))?;
            let write = async move { stdin.write_all(input).await };
            let (output, written) = tokio::join!(child.wait_with_output(), write);
            (output.map_err(on(project))?, written)
        }
    };
    if output.status.success() {
        written.map(|()| output).map_err(on(project))
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let diagnostic = [stdout.trim(), stderr.trim()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
        Err(tool(project, name)(ToolFailure::Exited { status: output.status, diagnostic }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reply {
    Ok { path: PathBuf, javascript: bool },
    Err(Failure),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Failure {
    Unavailable { diagnostic: String },
    Diagnostic { config: PathBuf, diagnostic: String },
    Ambiguous { candidates: Vec<PathBuf> },
    Excluded { config: PathBuf, root: PathBuf, target: PathBuf },
}

#[derive(Serialize)]
struct NodeProject {
    folder: PathBuf,
    configs: Vec<PathBuf>,
}

async fn node_project(folder: &Path, root: &Path) -> Result<Location, ProjectError> {
    let mut location = folder;
    let configs = loop {
        let mut entries = match fs_err::tokio::read_dir(location).await {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(Location::Ready(None)),
            observed => observed.map_err(on(location))?,
        };
        let mut configs = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(on(location))? {
            let file = entry.file_name();
            let file = Path::new(&file);
            let config =
                file.extension().is_some_and(|ext| ext == "json") && file.file_stem().is_some_and(|stem| stem == "tsconfig" || stem == "jsconfig" || stem.as_encoded_bytes().starts_with(b"tsconfig."));
            let inherited = location != folder;
            let shared = file.file_stem().is_some_and(|stem| stem == "tsconfig" || stem == "jsconfig");
            configs.extend((config && (!inherited || shared)).then(|| entry.path()));
        }
        match (configs.is_empty(), location.parent().filter(|parent| parent.starts_with(root))) {
            (true, Some(parent)) => location = parent,
            _ => break configs,
        }
    };
    match configs.as_slice() {
        [] => Ok(Location::Ready(Some(Placement { path: folder.join("zirbana/resources.ts"), target: Target::TypeScript }))),
        _ => Ok(Location::Node(NodeProject { folder: folder.into(), configs })),
    }
}

async fn typescript(requests: &[NodeProject], root: &Path, toolchain: Toolchain<'_>) -> Result<Vec<Result<Placement, ProjectError>>, ProjectError> {
    let Some(first) = requests.first() else { return Ok(Vec::new()) };
    let mut command = Command::new("node");
    command
        .current_dir(root)
        .args(["--input-type=module-typescript", "-e", include_str!("project/typescript.mts"), "--"])
        .arg(std::path::absolute(toolchain.compiler_root.unwrap_or(root)).map_err(on(root))?);
    let input = serde_json::to_vec(requests).map_err(|source| tool(&first.folder, "TypeScript")(ToolFailure::Input(source)))?;
    let output = run(command, &first.folder, "Node.js", toolchain, Some(&input)).await?;
    let replies = zirbana_document::wire::read::<Vec<Reply>>(&output.stdout).map_err(|source| tool(&first.folder, "TypeScript")(ToolFailure::Output(source)))?;
    (replies.len() == requests.len()).then_some(()).ok_or_else(|| tool(&first.folder, "TypeScript")(ToolFailure::Incomplete("project replies")))?;
    Ok(requests
        .iter()
        .zip(replies)
        .map(|(request, reply)| match reply {
            Reply::Ok { path, javascript } => Ok(Placement { path, target: if javascript { Target::JavaScript } else { Target::TypeScript } }),
            Reply::Err(Failure::Unavailable { diagnostic }) => Err(tool(&request.folder, "TypeScript")(ToolFailure::Unavailable(diagnostic))),
            Reply::Err(Failure::Diagnostic { config, diagnostic }) => Err(tool(&config, "TypeScript")(ToolFailure::Diagnostic(diagnostic))),
            Reply::Err(Failure::Ambiguous { candidates }) => Err(ProjectError::Ambiguous { project: request.folder.clone(), candidates }),
            Reply::Err(Failure::Excluded { config, root: compiler_root, target }) => Err(ProjectError::TypeScriptExcluded { config, root: compiler_root, target }),
        })
        .collect())
}
