use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::{GeneratedFile, Target, Toolchain, decode, on, run, tool};
use crate::errors::{ProjectError, ToolFailure};

// --- [TYPES] ---------------------------------------------------------------------------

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
        [] => Ok(Discovery::Placed(Some(GeneratedFile { path: folder.join("zirbana/resources.ts"), target: Target::TypeScript }))),
        _ => Ok(Discovery::Configured(Project { folder: folder.into(), configs })),
    }
}

pub(super) async fn locate(requests: &[Project], root: &Path, toolchain: Toolchain<'_>) -> Result<Vec<Result<GeneratedFile, ProjectError>>, ProjectError> {
    let Some(first) = requests.first() else { return Ok(Vec::new()) };
    let compiler = toolchain.compiler_root.unwrap_or(root);
    let mut command = Command::new("node");
    command.current_dir(root).args(["--input-type=module-typescript", "-e", include_str!("typescript.mts"), "--"]).arg(std::path::absolute(compiler).map_err(on(compiler))?);
    let input = serde_json::to_vec(requests).map_err(|source| tool(&first.folder, "TypeScript")(ToolFailure::Input(source)))?;
    let output = run(command, &first.folder, "Node.js", toolchain, Some(&input)).await?;
    let replies = decode::<Vec<Reply>>(&output.stdout).map_err(|source| tool(&first.folder, "TypeScript")(ToolFailure::Output(source)))?;
    (replies.len() == requests.len()).then_some(()).ok_or_else(|| tool(&first.folder, "TypeScript")(ToolFailure::Incomplete("project replies")))?;
    Ok(requests
        .iter()
        .zip(replies)
        .map(|(request, reply)| match reply {
            Reply::Ok { path, javascript } => Ok(GeneratedFile { path, target: if javascript { Target::JavaScript } else { Target::TypeScript } }),
            Reply::Err(Failure::Unavailable { diagnostic }) => Err(tool(&request.folder, "TypeScript")(ToolFailure::Unavailable(diagnostic))),
            Reply::Err(Failure::Diagnostic { config, diagnostic }) => Err(tool(&config, "TypeScript")(ToolFailure::Diagnostic(diagnostic))),
            Reply::Err(Failure::Ambiguous { candidates }) => Err(ProjectError::Ambiguous { project: request.folder.clone(), candidates }),
            Reply::Err(Failure::Excluded { config, root: compiler_root, target }) => Err(ProjectError::TypeScriptExcluded { config, root: compiler_root, target }),
        })
        .collect())
}
