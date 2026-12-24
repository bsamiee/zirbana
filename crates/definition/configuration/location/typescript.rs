use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};

use super::{GeneratedFile, Target, Workspace, present};
use crate::errors::{ProjectError, refused, unread};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reply {
    Ok { root: PathBuf },
    Err { project: PathBuf, reason: String, unavailable: bool },
}

#[derive(Serialize)]
struct Project {
    folder: PathBuf,
    file: PathBuf,
    javascript: bool,
    configs: Vec<PathBuf>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn script(folder: &Path, javascript: bool) -> GeneratedFile {
    let (target, extension) = if javascript { (Target::JavaScript, "js") } else { (Target::TypeScript, "ts") };
    GeneratedFile { path: folder.join("zirbana/resources").with_extension(extension), target }
}

fn is_config_file(name: &OsStr, in_folder: bool) -> bool {
    let file = Path::new(name);
    let stem = file.file_stem().and_then(OsStr::to_str).filter(|_| file.extension().is_some_and(|ext| ext == "json")).unwrap_or_default();
    matches!(stem, "tsconfig" | "jsconfig") || in_folder && stem.starts_with("tsconfig.")
}

async fn discover(folder: &Path, root: &Path) -> Result<Option<Vec<PathBuf>>, ProjectError> {
    for location in folder.ancestors().take_while(|location| *location == folder || location.starts_with(root)) {
        let Some(mut entries) = present(fs_err::tokio::read_dir(location).await).map_err(unread(location))? else { return Ok(None) };
        let mut configs = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(unread(location))? {
            configs.extend(is_config_file(&entry.file_name(), location == folder).then(|| entry.path()));
        }
        if !configs.is_empty() {
            configs.sort();
            return Ok(Some(configs));
        }
    }
    Ok(Some(Vec::new()))
}

pub(super) async fn locate(workspace: &Workspace<'_>, folders: BTreeSet<PathBuf>) -> BTreeMap<PathBuf, Result<Option<GeneratedFile>, ProjectError>> {
    let discovered = join_all(folders.into_iter().map(async |folder| {
        let configs = discover(&folder, &workspace.root).await;
        (folder, configs)
    }));
    let (projects, settled): (Vec<_>, BTreeMap<_, _>) = discovered.await.into_iter().partition_map(|(folder, configs)| match configs {
        Ok(Some(configs)) if !configs.is_empty() => {
            let javascript = configs.iter().all(|config| config.ends_with("jsconfig.json"));
            Either::Left(Project { folder, file: script(Path::new(""), javascript).path, javascript, configs })
        }
        configs => {
            let file = configs.map(|found| found.map(|_| script(&folder, false)));
            Either::Right((folder, file))
        }
    });
    let replies = match projects.first() {
        Some(first) => compiled(workspace, &projects, &first.folder).await,
        None => Ok(Vec::new()),
    };
    let located = projects.into_iter().enumerate().map(|(index, Project { folder, javascript, .. })| {
        let reply = replies.as_ref().map_err(Clone::clone).and_then(|replies| replies.get(index).ok_or_else(|| refused(&workspace.root, "TypeScript omitted a requested project")));
        let file = reply.and_then(|reply| match reply {
            Reply::Ok { root } => Ok(Some(script(root, javascript))),
            Reply::Err { project, reason, unavailable: true } => Err(ProjectError::Unavailable { tool: "TypeScript", project: project.clone(), reason: reason.clone() }),
            Reply::Err { project, reason, unavailable: false } => Err(refused(project, reason)),
        });
        (folder, file)
    });
    settled.into_iter().chain(located).collect()
}

async fn compiled(workspace: &Workspace<'_>, projects: &[Project], first: &Path) -> Result<Vec<Reply>, ProjectError> {
    let compiler = workspace.toolchain.compiler_root.unwrap_or(&workspace.root);
    let mut command = Command::new("node");
    command.current_dir(&workspace.root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(std::path::absolute(compiler).map_err(unread(compiler))?);
    let input = serde_json::to_vec(projects).map_err(|source| unread(first)(source.into()))?;
    workspace.evaluated(command, first, "TypeScript", &input).await
}
