use core::iter;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{collections::BTreeMap, collections::BTreeSet, io};

use itertools::Itertools;
use serde::Deserialize;
use zirbana::decoding::read;

use super::{Workspace, nearest};
use crate::errors::{ProjectError, blocking, inaccessible, refused};
use crate::reader::{Language, Reader};
use crate::typescript::SOURCE_IMPORTS;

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

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, checkout: &Path, is_site: bool) -> Result<Reader, ProjectError> {
    let folder = &folder.components().collect::<PathBuf>();
    let (start, root) = (folder.clone(), workspace.root.clone());
    let (configs, dependencies) = blocking(folder, move || Ok((discover_configs(&start, &root).map_err(inaccessible(&start))?, dependencies(&start, &root)?))).await?;
    let reader = |folder: &Path, language, imports_source: bool| Reader::within(folder, language, dependencies.into_iter().chain(imports_source.then(|| SOURCE_IMPORTS.to_owned())));
    let Some(first) = configs.first() else { return Ok(reader(folder, Language::TypeScript, true)) };
    let (scripts, typed): (Vec<_>, Vec<_>) = configs.iter().partition(|path| path.ends_with("jsconfig.json"));
    let (language, extension, projects) = if typed.is_empty() { (Language::JavaScript, "js", scripts) } else { (Language::TypeScript, "ts", typed) };
    let file = Reader::within(Path::new(""), language, []).path.with_extension(extension);
    let mut command = Command::new("node");
    command.current_dir(&workspace.root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]);
    command.args([&std::path::absolute(checkout).map_err(inaccessible(checkout))?, &file, folder]).args(projects);
    match workspace.evaluate(command, first, "TypeScript", &[]).await? {
        Reply::Located { folder, imports_source, incomplete_config } => {
            let is_script = language == Language::JavaScript;
            Ok(Reader { incomplete_config: incomplete_config.filter(|_| is_script && !is_site), ..reader(&folder, language, is_script || imports_source) })
        }
        Reply::Refused { project, reason } => Err(refused(&project, reason)),
        Reply::Unavailable(reason) => Err(ProjectError::new(first, io::ErrorKind::Other, format_args!("cannot be evaluated by TypeScript: {reason}"))),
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
