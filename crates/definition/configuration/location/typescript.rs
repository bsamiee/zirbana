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
    Ok { path: PathBuf, javascript: bool },
    Err { project: PathBuf, reason: String, unavailable: bool },
}

#[derive(Serialize)]
pub(super) struct Project {
    folder: PathBuf,
    configs: Vec<PathBuf>,
}

pub(super) enum Discovery {
    Placed(Option<GeneratedFile>),
    Configured(Project),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn discover(folder: &Path, root: &Path) -> Result<Discovery, ProjectError> {
    let mut location = folder;
    let configs = loop {
        let mut entries = match fs_err::tokio::read_dir(location).await {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(Discovery::Placed(None)),
            observed => observed.map_err(unread(location))?,
        };
        let mut configs = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(unread(location))? {
            let file = entry.file_name();
            let file = Path::new(&file);
            let stem = file.file_stem().and_then(|stem| stem.to_str()).filter(|_| file.extension().is_some_and(|ext| ext == "json")).unwrap_or_default();
            configs.extend((matches!(stem, "tsconfig" | "jsconfig") || location == folder && stem.starts_with("tsconfig.")).then(|| entry.path()));
        }
        match (configs.is_empty(), location.parent().filter(|parent| parent.starts_with(root))) {
            (true, Some(parent)) => location = parent,
            _ => break configs,
        }
    };
    Ok(match configs.as_slice() {
        [] => Discovery::Placed(Some(GeneratedFile { path: folder.join("zirbana/resources.ts"), target: Target::TypeScript })),
        _ => Discovery::Configured(Project { folder: folder.into(), configs }),
    })
}

pub(super) async fn locate(requests: &[Project], root: &Path, toolchain: Toolchain<'_>) -> Result<Vec<Result<GeneratedFile, ProjectError>>, ProjectError> {
    let Some(first) = requests.first() else { return Ok(Vec::new()) };
    let compiler = toolchain.compiler_root.unwrap_or(root);
    let mut command = Command::new("node");
    command.current_dir(root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(std::path::absolute(compiler).map_err(unread(compiler))?);
    let input = serde_json::to_vec(requests).map_err(|source| unread(&first.folder)(source.into()))?;
    let replies = decode::<Vec<Reply>>(&run(command, &first.folder, "Node.js", toolchain, &input).await?, &first.folder, "TypeScript")?;
    Ok(replies
        .into_iter()
        .map(|reply| match reply {
            Reply::Ok { path, javascript } => Ok(GeneratedFile { path, target: if javascript { Target::JavaScript } else { Target::TypeScript } }),
            Reply::Err { project, reason, unavailable: true } => Err(ProjectError::Unavailable { tool: "TypeScript", project, reason }),
            Reply::Err { project, reason, unavailable: false } => Err(refused(&project, reason)),
        })
        .collect())
}
