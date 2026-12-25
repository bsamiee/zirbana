use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use super::{GeneratedFile, Target, Workspace, present};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const COMPILER: &str = "TypeScript";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
struct Project {
    folder: PathBuf,
    file: PathBuf,
    configs: Vec<PathBuf>,
    #[serde(skip)]
    javascript: bool,
}

impl Project {
    fn new(folder: PathBuf, configs: BTreeSet<PathBuf>) -> Self {
        let javascript = configs.iter().all(|config| config.ends_with("jsconfig.json"));
        let configs = configs.into_iter().filter(|config| javascript || !config.ends_with("jsconfig.json")).collect();
        Self { folder, file: script(Path::new(""), javascript).path, configs, javascript }
    }

    fn located(self, reply: Reply) -> (PathBuf, Result<Option<GeneratedFile>, ProjectError>) {
        let file = match reply {
            Reply::Placed(root) => Ok(Some(script(&root, self.javascript))),
            Reply::Refused { project, reason } => Err(refused(&project, reason)),
            Reply::Unavailable(reason) => Err(ProjectError::Unavailable { tool: COMPILER, project: self.folder.clone(), reason }),
        };
        (self.folder, file)
    }
}

#[derive(Deserialize)]
enum Reply {
    Placed(PathBuf),
    Refused { project: PathBuf, reason: String },
    Unavailable(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn script(folder: &Path, javascript: bool) -> GeneratedFile {
    let (target, extension) = if javascript { (Target::JavaScript, "js") } else { (Target::TypeScript, "ts") };
    GeneratedFile { path: folder.join("zirbana/resources").with_extension(extension), target }
}

pub(super) async fn locate(workspace: &Workspace<'_>, folders: BTreeSet<PathBuf>) -> BTreeMap<PathBuf, Result<Option<GeneratedFile>, ProjectError>> {
    let discovered = join_all(folders.into_iter().map(async |folder| {
        let (at, root) = (folder.clone(), workspace.root.clone());
        let configs = spawn_blocking(move || discover(&at, &root)).await.map_err(io::Error::from).flatten().map_err(unread(&folder));
        (folder, configs)
    }));
    let (projects, settled): (Vec<_>, BTreeMap<_, _>) = discovered.await.into_iter().partition_map(|(folder, configs)| match configs {
        Ok(Some(configs)) if !configs.is_empty() => Either::Left(Project::new(folder, configs)),
        configs => {
            let file = configs.map(|found| found.map(|_| script(&folder, false)));
            Either::Right((folder, file))
        }
    });
    let replies = if projects.is_empty() { Ok(Vec::new()) } else { compiled(workspace, &projects).await };
    let located = match replies {
        Ok(replies) => Either::Left(iter::zip(projects, replies).map(|(project, reply)| project.located(reply))),
        Err(error) => Either::Right(projects.into_iter().map(move |project| (project.folder, Err(error.clone())))),
    };
    settled.into_iter().chain(located).collect()
}

fn discover(folder: &Path, root: &Path) -> io::Result<Option<BTreeSet<PathBuf>>> {
    let configs = |location: &Path| {
        let is_config = |name: &str| matches!(name, "tsconfig" | "jsconfig") || location == folder && name.starts_with("tsconfig.");
        let entries = fs_err::read_dir(location)?.map_ok(|entry| entry.path());
        entries.filter_ok(|path| path.file_name().and_then(|name| name.to_str()?.strip_suffix(".json")).is_some_and(is_config)).collect::<io::Result<BTreeSet<_>>>()
    };
    let Some(own) = present(configs(folder))? else { return Ok(None) };
    let inherited = folder.ancestors().skip(1).take_while(|location| location.starts_with(root)).map(configs);
    iter::chain([Ok(own)], inherited).find(|found| !found.as_ref().is_ok_and(BTreeSet::is_empty)).unwrap_or_else(|| Ok(BTreeSet::new())).map(Some)
}

async fn compiled(workspace: &Workspace<'_>, projects: &[Project]) -> Result<Vec<Reply>, ProjectError> {
    let root = &workspace.root;
    let compiler = std::path::absolute(workspace.toolchain.compiler_root.unwrap_or(root)).map_err(unread(root))?;
    let mut command = Command::new("node");
    command.current_dir(root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(compiler);
    let input = serde_json::to_vec(projects).map_err(|source| unread(root)(source.into()))?;
    workspace.evaluated(command, root, COMPILER, &input).await
}
