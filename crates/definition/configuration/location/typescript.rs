use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use itertools::Itertools;
use serde::Deserialize;
use tokio::task::spawn_blocking;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Target, Workspace};
use crate::errors::{ProjectError, unread};

// --- [VALUES] --------------------------------------------------------------------------

const COMPILER: &str = "TypeScript";

// --- [TYPES] ---------------------------------------------------------------------------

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

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path) -> Result<Option<GeneratedFile>, ProjectError> {
    let folder = &folder.components().collect::<PathBuf>();
    let (start, root) = (folder.clone(), workspace.root.clone());
    let found = spawn_blocking(move || discover(&start, &root)).await.map_err(io::Error::from).flatten().map_err(unread(folder))?;
    let Some(configs) = found else { return Ok(None) };
    let Some(config) = configs.first() else { return Ok(Some(script(folder, false))) };
    let javascript = configs.iter().all(|path| path.ends_with("jsconfig.json"));
    let compiler = std::path::absolute(workspace.toolchain.compiler_root.unwrap_or(&workspace.root)).map_err(unread(folder))?;
    let mut command = Command::new("node");
    command.current_dir(&workspace.root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]);
    command.args([&compiler, &script(Path::new(""), javascript).path, folder]).args(configs.iter().filter(|path| javascript || !path.ends_with("jsconfig.json")));
    match workspace.evaluated(command, config, COMPILER, &[]).await? {
        Reply::Placed(parent) => Ok(Some(script(&parent, javascript))),
        Reply::Refused { project, reason } => Err(ProjectError::Refused { project, reason }),
        Reply::Unavailable(reason) => Err(ProjectError::Unavailable { tool: COMPILER, project: config.clone(), reason }),
    }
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
