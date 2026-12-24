use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::{GeneratedFile, Target, Toolchain, decode, run};
use crate::errors::{ProjectError, refused, unread};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Reply {
    Ok { root: PathBuf },
    Err { project: PathBuf, reason: String, unavailable: bool },
}

#[derive(Serialize)]
pub(super) struct Project {
    folder: PathBuf,
    file: PathBuf,
    javascript: bool,
    configs: Vec<PathBuf>,
}

pub(super) enum Discovery {
    Placed(Option<GeneratedFile>),
    Configured(Project),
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

pub(super) async fn discover(folder: &Path, root: &Path) -> Result<Discovery, ProjectError> {
    let mut location = folder;
    let mut configs = loop {
        let mut entries = match fs_err::tokio::read_dir(location).await {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(Discovery::Placed(None)),
            observed => observed.map_err(unread(location))?,
        };
        let mut configs = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(unread(location))? {
            configs.extend(is_config_file(&entry.file_name(), location == folder).then(|| entry.path()));
        }
        match (configs.is_empty(), location.parent().filter(|parent| parent.starts_with(root))) {
            (true, Some(parent)) => location = parent,
            _ => break configs,
        }
    };
    configs.sort();
    Ok(match configs.as_slice() {
        [] => Discovery::Placed(Some(script(folder, false))),
        _ => {
            let javascript = configs.iter().all(|config| config.ends_with("jsconfig.json"));
            let file = script(Path::new(""), javascript).path;
            Discovery::Configured(Project { folder: folder.into(), file, javascript, configs })
        }
    })
}

pub(super) async fn locate(requests: &[Project], workspace: &Path, toolchain: Toolchain<'_>) -> Result<Vec<Result<GeneratedFile, ProjectError>>, ProjectError> {
    let Some(first) = requests.first() else { return Ok(Vec::new()) };
    let compiler = toolchain.compiler_root.unwrap_or(workspace);
    let mut command = Command::new("node");
    command.current_dir(workspace).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(std::path::absolute(compiler).map_err(unread(compiler))?);
    let input = serde_json::to_vec(requests).map_err(|source| unread(&first.folder)(source.into()))?;
    let replies = decode::<Vec<Reply>>(&run(command, &first.folder, "Node.js", toolchain, &input).await?, &first.folder, "TypeScript")?;
    Ok(replies
        .into_iter()
        .zip(requests)
        .map(|(reply, request)| match reply {
            Reply::Ok { root } => Ok(script(&root, request.javascript)),
            Reply::Err { project, reason, unavailable: true } => Err(ProjectError::Unavailable { tool: "TypeScript", project, reason }),
            Reply::Err { project, reason, unavailable: false } => Err(refused(&project, reason)),
        })
        .collect())
}
