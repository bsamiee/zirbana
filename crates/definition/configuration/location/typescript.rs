use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::process::Command;

use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Target, Workspace};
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
    let root = workspace.root.clone();
    let discovery = spawn_blocking(move || {
        folders.into_iter().map(|folder| folder.components().collect::<PathBuf>()).partition_map(|folder| match discover(&folder, &root) {
            Ok(Some(configs)) if !configs.is_empty() => Either::Left(Project::new(folder, configs)),
            found => {
                let file = found.map(|configs| configs.map(|_| script(&folder, false))).map_err(unread(&folder));
                Either::Right((folder, file))
            }
        })
    });
    let (projects, settled): (Vec<_>, BTreeMap<_, _>) = discovery.await.unwrap_or_else(|stopped| resume_unwind(stopped.into_panic()));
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
    let searched = folder.ancestors().take_while(|location| location.starts_with(root)).map(configs);
    existing(searched.find_or_last(|found| !found.as_ref().is_ok_and(BTreeSet::is_empty)).unwrap_or_else(|| Ok(BTreeSet::new())))
}

async fn compiled(workspace: &Workspace<'_>, projects: &[Project]) -> Result<Vec<Reply>, ProjectError> {
    let root = &workspace.root;
    let compiler = std::path::absolute(workspace.toolchain.compiler_root.unwrap_or(root)).map_err(unread(root))?;
    let mut command = Command::new("node");
    command.current_dir(root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(compiler);
    let input = serde_json::to_vec(projects).map_err(|source| unread(root)(source.into()))?;
    workspace.evaluated(command, root, COMPILER, &input).await
}
