use std::path::{Path, PathBuf};
use std::process::Command;
use std::{collections::BTreeMap, collections::BTreeSet, io};

use itertools::Itertools;
use serde::Deserialize;
use tokio::task::spawn_blocking;
use zirbana::decoding::read;

use super::{Library, Reader, Target, Workspace, nearest};
use crate::errors::{ProjectError, inaccessible, refused};

// --- [VALUES] --------------------------------------------------------------------------

const COMPILER: &str = "TypeScript";
const LIBRARY: &str = "zirbana";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
enum Reply {
    Located(PathBuf),
    Refused { project: PathBuf, reason: String },
    Unavailable(String),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    dependencies: BTreeMap<String, String>,
    peer_dependencies: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path) -> Result<Reader, ProjectError> {
    let folder = &folder.components().collect::<PathBuf>();
    let (start, root) = (folder.clone(), workspace.root.clone());
    let discovered = spawn_blocking(move || Ok::<_, ProjectError>((discover_configs(&start, &root).map_err(inaccessible(&start))?, find_library(&start, &root)?)));
    let (configs, library) = discovered.await.map_err(|stopped| inaccessible(folder)(stopped.into())).flatten()?;
    let Some(config) = configs.first() else { return Ok(Reader::within(folder, Target::TypeScript, library)) };
    let javascript = configs.iter().all(|path| path.ends_with("jsconfig.json"));
    let target = if javascript { Target::JavaScript } else { Target::TypeScript };
    let compiler = std::path::absolute(workspace.toolchain.compiler_root.unwrap_or(&workspace.root)).map_err(inaccessible(folder))?;
    let mut command = Command::new("node");
    command.current_dir(&workspace.root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]);
    command.args([&compiler, &Reader::within(Path::new(""), target, library).path, folder]).args(configs.iter().filter(|path| javascript || !path.ends_with("jsconfig.json")));
    match workspace.evaluate(command, config, COMPILER, &[]).await? {
        Reply::Located(parent) => Ok(Reader::within(&parent, target, library)),
        Reply::Refused { project, reason } => Err(ProjectError::Refused { project, reason }),
        Reply::Unavailable(reason) => Err(ProjectError::Unavailable { tool: COMPILER, project: config.clone(), reason }),
    }
}

fn discover_configs(folder: &Path, root: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let configs = |location: &Path| {
        let is_config = |name: &str| matches!(name, "tsconfig" | "jsconfig") || location == folder && name.starts_with("tsconfig.");
        let entries = fs_err::read_dir(location)?.map_ok(|entry| entry.path());
        entries.filter_ok(|path| path.file_name().and_then(|name| name.to_str()?.strip_suffix(".json")).is_some_and(is_config)).collect::<io::Result<BTreeSet<_>>>()
    };
    let searched = folder.ancestors().take_while(|location| location.starts_with(root)).map(configs);
    searched.find_or_last(|found| !found.as_ref().is_ok_and(BTreeSet::is_empty)).unwrap_or_else(|| Ok(BTreeSet::new()))
}

fn find_library(folder: &Path, root: &Path) -> Result<Library, ProjectError> {
    let manifest = nearest(folder, root, &["package.json"])?;
    let manifest = manifest.map(|(file, text)| read::<Manifest>(text.as_bytes()).map_err(|error| refused(&file, format_args!("holds no package manifest: {error}")))).transpose()?;
    let Manifest { dependencies, peer_dependencies } = manifest.unwrap_or_default();
    Ok(if dependencies.contains_key(LIBRARY) || peer_dependencies.contains_key(LIBRARY) { Library::Referenced } else { Library::Embedded })
}
