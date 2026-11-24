//! Codegen and checks that need the Rust types: the interface description, the source generated from it, and the version each package states.

use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde_json::Value;
use serde_path_to_error::Track;
use zirbana_codegen::{CodegenError, python, typescript};
use zirbana_document::Document;

/// Release of the workspace, the one version every package states.
const WORKSPACE: &str = env!("CARGO_PKG_VERSION");

/// Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, and each package's version.
#[derive(Debug, Clone, Copy, clap::Parser)]
pub enum Command {
    /// Writes `zirbana.schema.json` and the source generated from it, and removes each generated file it no longer writes
    Write,
    /// Fails when a written file is stale or orphaned, or a package's version differs from the workspace's
    Check,
}

/// Each way a task of `xtask` fails.
#[derive(Debug, thiserror::Error)]
pub enum XtaskError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codegen(#[from] CodegenError),
    #[error("could not write the interface description")]
    Description(#[from] serde_json::Error),
    #[error("could not walk the generated files")]
    Walk(#[from] ignore::Error),
    #[error("`{path}` is not a manifest with a version", path = path.display())]
    Manifest { path: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{path}` states version `{found}`, where the workspace states `{WORKSPACE}`", path = path.display())]
    Version { path: PathBuf, found: String },
    #[error("stale, run `cargo xtask write`:{}", fmt::from_fn(|out| paths.iter().try_for_each(|path| write!(out, " `{}`", path.display()))))]
    Stale { paths: NEVec<PathBuf> },
}

impl From<XtaskError> for sysexits::ExitCode {
    fn from(value: XtaskError) -> Self {
        match value {
            XtaskError::Io(source) => source.into(),
            XtaskError::Walk(source) => source.into_io_error().map_or(Self::Software, Self::from),
            XtaskError::Codegen(_) | XtaskError::Description(_) => Self::Software,
            XtaskError::Manifest { path: _, source: _ } | XtaskError::Version { path: _, found: _ } | XtaskError::Stale { paths: _ } => Self::DataErr,
        }
    }
}

/// The part of a package manifest this task reads.
#[derive(Deserialize)]
struct Manifest {
    version: String,
}

/// Runs `command` over the repository at `root`, against each file the Rust types state there.
///
/// A generated file is one under the deepest folder that holds every file a package's generator writes, hidden or not, unless an ignore file
/// of the repository at `root` names it, in a Git checkout and in an export of one alike.
pub fn run(command: Command, root: &Path) -> Result<(), XtaskError> {
    let description = schemars::schema_for!(Document);
    let packages =
        [("packages/javascript/zirbana", typescript::builders::modules as fn(&Value) -> Result<Vec<(PathBuf, String)>, CodegenError>), ("packages/python/zirbana", python::builders::modules)];
    let generated = packages
        .into_iter()
        .map(|(package, generator)| generator(description.as_value()).map(|modules| modules.into_iter().map(|(path, text)| (Path::new(package).join(path), text)).collect::<Vec<_>>()))
        .collect::<Result<Vec<_>, _>>()?;
    let folders = generated
        .iter()
        .filter_map(|modules| modules.iter().filter_map(|(path, _)| path.parent()).reduce(|left, right| left.ancestors().find(|ancestor| right.starts_with(ancestor)).unwrap_or(left)))
        .map(|folder| root.join(folder))
        .collect::<Vec<_>>();
    let mut walked = WalkBuilder::new(root)
        .standard_filters(false)
        .add_custom_ignore_filename(".gitignore")
        .add_custom_ignore_filename(".ignore")
        .filter_entry(move |entry| folders.iter().any(|folder| entry.path().starts_with(folder) || folder.starts_with(entry.path())))
        .build()
        .filter_map(|entry| match &entry {
            Ok(entry) if let Some(source) = entry.error() => Some(Err(source.clone())),
            Ok(entry) if entry.file_type().is_some_and(|kind| !kind.is_dir()) => entry.path().strip_prefix(root).ok().map(|path| Ok(path.to_path_buf())),
            Ok(_) => None,
            Err(source) => Some(Err(source.clone())),
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut schema = serde_json::to_string_pretty(&description)?;
    schema.push('\n');
    let wanted = iter::once((PathBuf::from("zirbana.schema.json"), schema)).chain(generated.into_iter().flatten()).collect::<BTreeMap<_, _>>();
    walked.retain(|path| !wanted.contains_key(path));
    match command {
        Command::Write => {
            walked.into_iter().map(|path| root.join(path)).try_for_each(fs_err::remove_file)?;
            wanted.into_iter().try_for_each(|(path, text)| {
                let path = root.join(path);
                path.parent().map_or(Ok(()), fs_err::create_dir_all).and_then(|()| fs_err::write(path, text)).map_err(XtaskError::from)
            })
        }
        Command::Check => {
            ["packages/javascript/zirbana/package.json", "packages/javascript/worker/package.json"].into_iter().try_for_each(|manifest| {
                let text = fs_err::read_to_string(root.join(manifest))?;
                let (mut json, mut track) = (serde_json::Deserializer::from_str(&text), Track::new());
                let Manifest { version } = Manifest::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))
                    .and_then(|decoded| json.end().map(|()| decoded))
                    .map_err(|source| XtaskError::Manifest { path: PathBuf::from(manifest), source: serde_path_to_error::Error::new(track.path(), source) })?;
                (version == WORKSPACE).ok_or_else(|| XtaskError::Version { path: PathBuf::from(manifest), found: version })
            })?;
            let stale = wanted
                .into_iter()
                .filter_map(|(path, text)| match fs_err::read(root.join(&path)) {
                    Ok(found) => (found != text.as_bytes()).then_some(Ok(path)),
                    Err(source) if source.kind() == io::ErrorKind::NotFound => Some(Ok(path)),
                    Err(source) => Some(Err(source)),
                })
                .chain(walked.into_iter().map(Ok))
                .collect::<io::Result<Vec<_>>>()?;
            NEVec::try_from_vec(stale).map_or(Ok(()), |paths| Err(XtaskError::Stale { paths }))
        }
    }
}
