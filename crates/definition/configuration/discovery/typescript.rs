use core::iter;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{collections::BTreeMap, collections::BTreeSet, io};

use itertools::Itertools;
use serde::Deserialize;
use tokio::task::spawn_blocking;
use zirbana::decoding::read;

use super::{Workspace, nearest};
use crate::access::Library;
use crate::errors::{ProjectError, inaccessible, refused};
use crate::reader::{Language, Reader};
use crate::typescript::SOURCE_IMPORTS;

// --- [VALUES] --------------------------------------------------------------------------

const COMPILER: &str = "TypeScript";
const LIBRARY: &str = "zirbana";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
enum Reply {
    #[serde(rename_all = "camelCase")]
    Located {
        folder: PathBuf,
        imports_source: bool,
        incomplete_config: Option<PathBuf>,
    },
    Refused {
        project: PathBuf,
        reason: String,
    },
    Unavailable(String),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    dependencies: BTreeMap<String, String>,
    peer_dependencies: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, is_site: bool) -> Result<Reader, ProjectError> {
    let folder = &folder.components().collect::<PathBuf>();
    let (start, root) = (folder.clone(), workspace.root.clone());
    let discovered = spawn_blocking(move || Ok::<_, ProjectError>((discover_configs(&start, &root).map_err(inaccessible(&start))?, dependencies(&start, &root)?)));
    let (configs, dependencies) = discovered.await.map_err(|stopped| inaccessible(folder)(stopped.into())).flatten()?;
    let library = if dependencies.contains(LIBRARY) { Library::Referenced } else { Library::Embedded };
    let reader = |folder: &Path, language, imports_source: bool| {
        let features = dependencies.into_iter().chain(imports_source.then(|| SOURCE_IMPORTS.to_owned())).collect();
        Reader { features, ..Reader::within(folder, language, library) }
    };
    let Some(first) = configs.first() else { return Ok(reader(folder, Language::TypeScript, true)) };
    let (scripts, typed): (Vec<_>, Vec<_>) = configs.iter().partition(|path| path.ends_with("jsconfig.json"));
    let (language, extension, projects) = if typed.is_empty() { (Language::JavaScript, "js", scripts) } else { (Language::TypeScript, "ts", typed) };
    let compiler = std::path::absolute(workspace.toolchain.compiler_root.unwrap_or(&workspace.root)).map_err(inaccessible(folder))?;
    let mut command = Command::new("node");
    command.current_dir(&workspace.root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]);
    command.args([&compiler, &Reader::within(Path::new(""), language, library).path.with_extension(extension), folder]).args(projects);
    match workspace.evaluate(command, first, COMPILER, &[]).await? {
        Reply::Located { folder, imports_source, incomplete_config } => {
            let is_script = language == Language::JavaScript;
            Ok(Reader { incomplete_config: incomplete_config.filter(|_| is_script && !is_site), ..reader(&folder, language, is_script || imports_source) })
        }
        Reply::Refused { project, reason } => Err(ProjectError::Refused { project, reason }),
        Reply::Unavailable(reason) => Err(ProjectError::Unavailable { tool: COMPILER, project: first.clone(), reason }),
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

fn dependencies(folder: &Path, root: &Path) -> Result<BTreeSet<String>, ProjectError> {
    let manifest = nearest(folder, root, &["package.json"])?;
    let manifest = manifest.map(|(file, text)| read::<Manifest>(text.as_bytes()).map_err(|error| refused(&file, format_args!("holds no package manifest: {error}")))).transpose()?;
    let Manifest { dependencies, peer_dependencies } = manifest.unwrap_or_default();
    Ok(iter::chain(dependencies, peer_dependencies).map(|(name, _)| name).collect())
}
